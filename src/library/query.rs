//! Library query language (README §10.3) compiled to a parameterised SQLite
//! `WHERE` clause, plus the sort expressions of autoplaylists (§10.4).
//!
//! # Using the output
//!
//! [`compile`] returns a [`Compiled`] whose `where_sql` uses the aliases of
//! this fixed statement shape:
//!
//! ```text
//! SELECT t.id FROM tracks t
//!   LEFT JOIN stats s ON s.key = t.path || '#' || t.subsong
//!  WHERE <library filters> AND <where_sql>
//! ```
//!
//! `params` bind to the `?` placeholders in order; user text never becomes
//! SQL text. `where_sql` can always be combined with `AND` as is (a top-level
//! `AND`/`OR` group comes parenthesised). `uses_stats` says whether `s.*` is
//! referenced; when it is false SQLite drops the stats join on its own.
//!
//! The database layer registers two deterministic scalar functions, both
//! returning NULL for NULL:
//!
//! * `lfold(x)`: [`fold`], the case folding applied to both sides of every
//!   text comparison. `tracks_fts` must be filled with `fold()`-ed text too.
//! * `lfilename(x)`: [`file_name`], the file-name part of a Windows path.
//!
//! # Grammar
//!
//! Keywords and field names are case-insensitive; they are compared after
//! [`fold`], so Turkish spellings such as `İS` or `ıs` work as well.
//!
//! ```text
//! expr      := and ("OR" and)*
//! and       := unary (["AND"] unary)*        -- side by side means AND
//! unary     := "NOT" unary | "(" expr ")" | predicate | word
//! predicate := field ("HAS" | "IS" | "GREATER" | "LESS") value
//!            | field ("MISSING" | "PRESENT")
//!            | field "DURING" "LAST" n ("DAY" | "DAYS" | "WEEK" | "WEEKS")
//! field     := artist | album artist | album | title | genre | composer | date
//!            | year | tracknumber | codec | bitrate | samplerate | rating
//!            | playcount | skipcount | last played | added | path | filename
//!            | comment | bpm | key | true peak | lra | album true peak | album lra
//! value     := plain word | "quoted text" | number
//! word      := plain word | "quoted phrase"
//! ```
//!
//! Precedence, tightest first: `NOT`, `AND` (explicit or implicit), `OR`.
//! `a OR b c` means `a OR (b AND c)`; `NOT a b` means `(NOT a) AND b`.
//!
//! Ambiguities are resolved as follows:
//!
//! * A field name starts a predicate only when an operator keyword follows
//!   it; otherwise it is a plain word (`artist` alone searches "artist").
//! * A word that is not a field name never starts a predicate, so titles
//!   such as `What Is Love` or `Less Than Zero` are searched as plain words.
//!   The flip side is that a misspelt field (`artst IS x`) is a word search.
//! * Bare `AND`/`OR`/`NOT` are always operators; quote them to search for
//!   them (`"not"`). The token after `HAS`/`IS`/`GREATER`/`LESS` is the value
//!   even when it is another keyword or a field name (`title IS less`), but
//!   `AND`/`OR`/`NOT` and parentheses are never bare values.
//! * Two-word fields may be written plainly, quoted or with an underscore:
//!   `album artist`, `"album artist"`, `album_artist`.
//! * Inside quotes `""` is a literal `"`; a `"` also ends a plain word.
//!   Control characters count as spaces.
//!
//! # Semantics
//!
//! * Words: every plain word must occur as a token prefix in title, artist,
//!   album artist, album or genre (one FTS5 `MATCH`); a quoted phrase must
//!   occur as a phrase. Words joined by `AND`/`OR` share a single `MATCH`.
//!   Words without letters or digits (`-`, `&`) are ignored since FTS5 does
//!   not index them. FTS5's default tokenizer also strips diacritics, so word
//!   search is accent-insensitive (`baris` finds "Barış"); field predicates
//!   are not.
//! * Text fields: `HAS` is a folded substring test and `IS` folded equality;
//!   for artist, album artist, genre and composer `IS` also matches any single
//!   value in `track_values` (album artist falls back to the artist values when
//!   the album artist tag is empty, like the column itself). `GREATER` and
//!   `LESS` compare folded text, or the raw text for `date`, so
//!   `date GREATER 2015` matches "2015-03-01"; `LESS` skips empty values.
//! * Numeric fields (year, tracknumber, bitrate in kbps, samplerate in Hz,
//!   rating, playcount, last played and added in Unix seconds): `IS`,
//!   `GREATER` and `LESS` need a number; `HAS` matches the decimal text
//!   (`year HAS 19`). A rating of 0 counts as unrated and an unplayed track
//!   has playcount 0.
//! * `MISSING` matches NULL or empty text, NULL numbers, unrated tracks and
//!   playcount 0; `PRESENT` is its negation.
//! * `DURING LAST n DAYS|WEEKS` (`last played` and `added` only) keeps
//!   values at or after `now_unix - n days`; `n` may be fractional.
//! * `NOT` first turns an unknown (NULL) result into false, so
//!   `NOT genre IS rock` includes tracks without a genre.

use std::fmt;

/// A value bound to one `?` placeholder of [`Compiled::where_sql`].
#[derive(Debug, Clone, PartialEq)]
pub enum SqlValue {
    /// A TEXT parameter.
    Text(String),
    /// An INTEGER parameter.
    Int(i64),
    /// A REAL parameter.
    Real(f64),
}

/// A compiled query; see the [module documentation](self).
#[derive(Debug, Clone, PartialEq)]
pub struct Compiled {
    /// Boolean SQL expression over the aliases `t` (tracks) and `s` (stats).
    /// `1` matches every track.
    pub where_sql: String,
    /// Parameters for the `?` placeholders of `where_sql`, in order.
    pub params: Vec<SqlValue>,
    /// Whether `where_sql` references the stats table `s`.
    pub uses_stats: bool,
}

/// Why a query could not be compiled.
///
/// `pos` is the 1-based position, counted in characters (Unicode scalar
/// values, not bytes), of the token the message is about; a problem at the
/// end of the input points one past the last character.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryError {
    /// A `"` without its closing `"`.
    UnclosedQuote { pos: usize },
    /// A `(` without its closing `)`.
    UnclosedParen { pos: usize },
    /// A `)` without an opening `(`.
    UnmatchedParen { pos: usize },
    /// `()` with nothing inside.
    EmptyParens { pos: usize },
    /// `AND`/`OR` without a term on both sides, or `NOT` without a term
    /// after it.
    DanglingOperator { op: &'static str, pos: usize },
    /// `HAS`/`IS`/`GREATER`/`LESS` without a value.
    MissingValue { op: &'static str, pos: usize },
    /// A numeric field compared with something that is not a number.
    ExpectedNumber { field: &'static str, pos: usize },
    /// An operator the field does not support (`DURING` outside
    /// `last played` and `added`).
    InvalidOperator {
        field: &'static str,
        op: &'static str,
        pos: usize,
    },
    /// A keyword the syntax requires is missing (`LAST`, `DAYS or WEEKS`).
    ExpectedKeyword { expected: &'static str, pos: usize },
    /// A number that is negative where it may not be, or too large.
    NumberOutOfRange { pos: usize },
    /// More than 32 nested parentheses/`NOT`s or more than 256 terms.
    TooComplex { pos: usize },
}

impl QueryError {
    /// The 1-based character position the error refers to.
    pub fn position(&self) -> usize {
        match self {
            Self::UnclosedQuote { pos }
            | Self::UnclosedParen { pos }
            | Self::UnmatchedParen { pos }
            | Self::EmptyParens { pos }
            | Self::DanglingOperator { pos, .. }
            | Self::MissingValue { pos, .. }
            | Self::ExpectedNumber { pos, .. }
            | Self::InvalidOperator { pos, .. }
            | Self::ExpectedKeyword { pos, .. }
            | Self::NumberOutOfRange { pos }
            | Self::TooComplex { pos } => *pos,
        }
    }
}

/// The message in the current language. Keywords (`NOT`, `HAS`, `LAST`…) and field
/// names are the query language's and stay as they are.
impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::UnclosedQuote { pos } => crate::t!("query.unclosed_quote", pos = pos),
            Self::UnclosedParen { pos } => crate::t!("query.unclosed_paren", pos = pos),
            Self::UnmatchedParen { pos } => crate::t!("query.unmatched_paren", pos = pos),
            Self::EmptyParens { pos } => crate::t!("query.empty_parens", pos = pos),
            Self::DanglingOperator { op: "NOT", pos } => {
                crate::t!("query.not_needs_term", pos = pos)
            }
            Self::DanglingOperator { op, pos } => {
                crate::t!("query.needs_both_sides", op = op, pos = pos)
            }
            Self::MissingValue { op, pos } => crate::t!("query.needs_value", op = op, pos = pos),
            Self::ExpectedNumber { field, pos } => {
                crate::t!("query.needs_number", field = field, pos = pos)
            }
            Self::InvalidOperator { field, op, pos } => {
                crate::t!("query.invalid_operator", op = op, field = field, pos = pos)
            }
            Self::ExpectedKeyword { expected, pos } => {
                let expected = match *expected {
                    "a search term" => crate::t!("query.a_search_term"),
                    "DAYS or WEEKS" => crate::t!("query.days_or_weeks"),
                    keyword => keyword,
                };
                crate::t!("query.expected", expected = expected, pos = pos)
            }
            Self::NumberOutOfRange { pos } => crate::t!("query.number_out_of_range", pos = pos),
            Self::TooComplex { pos } => crate::t!("query.too_complex", pos = pos),
        };
        f.write_str(&text)
    }
}

impl std::error::Error for QueryError {}

/// The field names of the grammar in their canonical spelling; [`order_by`]
/// accepts these plus `"random"`.
pub const FIELD_NAMES: [&str; 26] = [
    "artist",
    "album artist",
    "album",
    "title",
    "genre",
    "composer",
    "date",
    "year",
    "tracknumber",
    "codec",
    "bitrate",
    "samplerate",
    "rating",
    "playcount",
    "skipcount",
    "last played",
    "added",
    "path",
    "filename",
    "comment",
    "bpm",
    "key",
    "true peak",
    "lra",
    "album true peak",
    "album lra",
];

/// Compiles `query` into a `WHERE` expression; `now_unix` anchors
/// `DURING LAST …`. An empty or all-whitespace query compiles to `1`.
pub fn compile(query: &str, now_unix: i64) -> Result<Compiled, QueryError> {
    let frag = match parse(query, now_unix)? {
        Some(node) => into_frag(generate(&node)),
        None => Frag::Const(true),
    };
    Ok(match frag {
        Frag::Const(all) => Compiled {
            where_sql: if all { "1" } else { "0" }.to_owned(),
            params: Vec::new(),
            uses_stats: false,
        },
        Frag::Sql(sql) => Compiled {
            where_sql: if sql.prec <= Prec::And {
                format!("({})", sql.text)
            } else {
                sql.text
            },
            params: sql.params,
            uses_stats: sql.stats,
        },
    })
}

/// The `ORDER BY` expression list (without the keywords) for an autoplaylist
/// sorted by `field`, a grammar field name or `"random"`. Ties are broken in
/// library order (album artist, album, disc, track, path, subsong), always
/// ascending. Returns `None` for unknown names.
pub fn order_by(field: &str, descending: bool) -> Option<String> {
    if normalize_name(field) == "random" {
        return Some("RANDOM()".to_owned());
    }
    let key = ordered_col(Field::lookup(field)?);
    let dir = if descending { "DESC" } else { "ASC" };
    Some(format!("{key} {dir}, {TIE_BREAK}"))
}

/// What [`order_by`] sorts a field by, for sorting outside SQL (see
/// [`sort_column`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortColumn {
    /// The column expression over the aliases `t` and `s`.
    pub expr: &'static str,
    /// Whether values compare folded (text fields: [`fold`] of the value as text,
    /// NULL first) rather than as stored.
    pub folded: bool,
    /// Whether the value is the [`file_name`] of `expr` (the `filename` field, whose
    /// `ORDER BY` uses `lfilename(t.path)`): taken outside SQL, it costs no function
    /// call and no string per row.
    pub file_name: bool,
}

/// The column [`order_by`] sorts `field` by; `None` for `random` and unknown fields.
/// Lets the database sort large results outside SQL with the same order (see
/// `Db::search_ids`).
pub fn sort_column(field: &str) -> Option<SortColumn> {
    if sort_is_random(field) {
        return None;
    }
    let f = Field::lookup(field)?;
    let file_name = f == Field::FileName;
    Some(SortColumn {
        expr: if file_name {
            Field::Path.sql()
        } else {
            f.sql()
        },
        folded: f.kind() == Kind::Text,
        file_name,
    })
}

/// Whether `field` is `random` (any order; [`order_by`] gives `RANDOM()`).
pub fn sort_is_random(field: &str) -> bool {
    normalize_name(field) == "random"
}

/// Whether [`order_by`] for `field` references the stats table `s`.
pub fn sort_uses_stats(field: &str) -> bool {
    Field::lookup(field).is_some_and(Field::uses_stats)
}

/// Folds `s` for case-insensitive matching (the `lfold` SQL function).
///
/// Unicode lowercase, except that `I`, `İ`, `ı` and `i` all become `i` (a
/// combining dot above, U+0307, right after them is dropped) so Turkish text
/// matches however it was typed; also `ς` becomes `σ` and `ß`/`ẞ` become
/// `ss`, as in Unicode case folding.
pub fn fold(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(s.len());
    fold_chars(s, |c| out.push(c));
    out
}

/// [`fold`] of `s` appended to `out` (sorting folds every value of a large result
/// into one buffer instead of one string each).
pub fn fold_into(s: &str, out: &mut Vec<u8>) {
    if s.is_ascii() {
        out.extend(s.bytes().map(|b| b.to_ascii_lowercase()));
    } else {
        fold_chars(s, |c| {
            out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
        });
    }
}

/// The characters of [`fold`]`(s)`, one by one.
fn fold_chars(s: &str, mut emit: impl FnMut(char)) {
    let mut after_i = false;
    for c in s.chars() {
        if c.is_ascii() {
            // Runs once per row inside SQL: keep the common case cheap.
            let lower = c.to_ascii_lowercase();
            emit(lower);
            after_i = lower == 'i';
            continue;
        }
        match c {
            'İ' | 'ı' => {
                emit('i');
                after_i = true;
                continue;
            }
            '\u{307}' if after_i => continue,
            'ς' => emit('σ'),
            'ß' | 'ẞ' => {
                emit('s');
                emit('s');
            }
            _ => c.to_lowercase().for_each(&mut emit),
        }
        after_i = false;
    }
}

/// The file-name part of a Windows path: the text after the last `\` or
/// `/` (the `lfilename` SQL function).
pub fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

// ---------------------------------------------------------------------------
// Fields
// ---------------------------------------------------------------------------

/// Nesting limit for parentheses and `NOT` (keeps recursion and the SQL
/// expression depth bounded).
const MAX_DEPTH: usize = 32;
/// Limit on predicates plus words (keeps SQLite's 1000-level expression
/// depth and variable limits out of reach).
const MAX_TERMS: usize = 256;
const DAY: i64 = 86_400;
const FTS_SQL: &str = "t.id IN (SELECT rowid FROM tracks_fts WHERE tracks_fts MATCH ?)";
const TIE_BREAK: &str = "COALESCE(NULLIF(t.album_artist, ''), t.artist) COLLATE NOCASE, \
                         t.album COLLATE NOCASE, t.disc_no, t.track_no, t.path, t.subsong";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Artist,
    AlbumArtist,
    Album,
    Title,
    Genre,
    Composer,
    Date,
    Year,
    TrackNumber,
    Codec,
    Bitrate,
    SampleRate,
    Rating,
    PlayCount,
    SkipCount,
    LastPlayed,
    Added,
    Path,
    FileName,
    Comment,
    /// Faz 44: the tempo, compared as shown (whole BPM).
    Bpm,
    /// Faz 44: the musical key; values in any notation (`A minor`, `8A`, `1m`).
    Key,
    /// Faz 46: true peak (dBTP, compared as shown: 0.01) and loudness range (LU,
    /// 0.1) of the track and of its album, from the ReplayGain scan.
    TruePeak,
    Lra,
    AlbumTruePeak,
    AlbumLra,
}

/// How a field compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Folded text.
    Text,
    /// Text that `GREATER`/`LESS` compare raw.
    Date,
    /// A number.
    Number,
    /// Unix seconds: a number that also supports `DURING`.
    Time,
}

impl Field {
    const ALL: [Field; 26] = [
        Field::Artist,
        Field::AlbumArtist,
        Field::Album,
        Field::Title,
        Field::Genre,
        Field::Composer,
        Field::Date,
        Field::Year,
        Field::TrackNumber,
        Field::Codec,
        Field::Bitrate,
        Field::SampleRate,
        Field::Rating,
        Field::PlayCount,
        Field::SkipCount,
        Field::LastPlayed,
        Field::Added,
        Field::Path,
        Field::FileName,
        Field::Comment,
        Field::Bpm,
        Field::Key,
        Field::TruePeak,
        Field::Lra,
        Field::AlbumTruePeak,
        Field::AlbumLra,
    ];

    fn name(self) -> &'static str {
        match self {
            Field::Artist => "artist",
            Field::AlbumArtist => "album artist",
            Field::Album => "album",
            Field::Title => "title",
            Field::Genre => "genre",
            Field::Composer => "composer",
            Field::Date => "date",
            Field::Year => "year",
            Field::TrackNumber => "tracknumber",
            Field::Codec => "codec",
            Field::Bitrate => "bitrate",
            Field::SampleRate => "samplerate",
            Field::Rating => "rating",
            Field::PlayCount => "playcount",
            Field::SkipCount => "skipcount",
            Field::LastPlayed => "last played",
            Field::Added => "added",
            Field::Path => "path",
            Field::FileName => "filename",
            Field::Comment => "comment",
            Field::Bpm => "bpm",
            Field::Key => "key",
            Field::TruePeak => "true peak",
            Field::Lra => "lra",
            Field::AlbumTruePeak => "album true peak",
            Field::AlbumLra => "album lra",
        }
    }

    /// Finds a field by name, ignoring case, `_` vs space and extra spaces.
    fn lookup(name: &str) -> Option<Field> {
        let wanted = normalize_name(name);
        Field::ALL.into_iter().find(|f| f.name() == wanted)
    }

    fn kind(self) -> Kind {
        match self {
            Field::Date => Kind::Date,
            Field::Year
            | Field::TrackNumber
            | Field::Bitrate
            | Field::SampleRate
            | Field::Rating
            | Field::PlayCount
            | Field::SkipCount
            | Field::Bpm
            | Field::TruePeak
            | Field::Lra
            | Field::AlbumTruePeak
            | Field::AlbumLra => Kind::Number,
            Field::LastPlayed | Field::Added => Kind::Time,
            Field::Artist
            | Field::AlbumArtist
            | Field::Album
            | Field::Title
            | Field::Genre
            | Field::Composer
            | Field::Codec
            | Field::Path
            | Field::FileName
            | Field::Comment
            | Field::Key => Kind::Text,
        }
    }

    /// The column expression (README §10.1 schema).
    fn sql(self) -> &'static str {
        match self {
            Field::Artist => "t.artist",
            Field::AlbumArtist => "COALESCE(NULLIF(t.album_artist, ''), t.artist)",
            Field::Album => "t.album",
            Field::Title => "t.title",
            Field::Genre => "t.genre",
            Field::Composer => "t.composer",
            Field::Date => "t.date",
            Field::Year => "t.year",
            Field::TrackNumber => "t.track_no",
            Field::Codec => "t.codec",
            Field::Bitrate => "t.bitrate",
            Field::SampleRate => "t.samplerate",
            // 0 means "no rating", exactly like NULL.
            Field::Rating => "NULLIF(s.rating, 0)",
            Field::PlayCount => "COALESCE(s.play_count, 0)",
            Field::SkipCount => "COALESCE(s.skip_count, 0)",
            Field::LastPlayed => "s.last_played",
            Field::Added => "t.added",
            Field::Path => "t.path",
            Field::FileName => "lfilename(t.path)",
            Field::Comment => "t.comment",
            Field::Bpm => "ROUND(t.bpm)",
            Field::Key => "t.initial_key",
            Field::TruePeak => "ROUND(t.true_peak, 2)",
            Field::Lra => "ROUND(t.lra, 1)",
            Field::AlbumTruePeak => "ROUND(t.album_true_peak, 2)",
            Field::AlbumLra => "ROUND(t.album_lra, 1)",
        }
    }

    /// The `track_values.field` holding the individual values of a
    /// multi-value field.
    fn values_field(self) -> Option<&'static str> {
        match self {
            Field::Artist => Some("artist"),
            Field::AlbumArtist => Some("album_artist"),
            Field::Genre => Some("genre"),
            Field::Composer => Some("composer"),
            _ => None,
        }
    }

    fn uses_stats(self) -> bool {
        matches!(
            self,
            Field::Rating | Field::PlayCount | Field::SkipCount | Field::LastPlayed
        )
    }

    /// Whether the column expression can be NULL.
    fn nullable(self) -> bool {
        !matches!(self, Field::PlayCount | Field::SkipCount | Field::Path)
    }
}

fn normalize_name(name: &str) -> String {
    fold(name)
        .split(|c: char| c.is_whitespace() || c == '_')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The expression `GREATER`/`LESS` and sorting use for a field.
fn ordered_col(field: Field) -> String {
    match field.kind() {
        Kind::Text => format!("lfold({})", field.sql()),
        Kind::Date | Kind::Number | Kind::Time => field.sql().to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokKind {
    Word,
    Quoted,
    Open,
    Close,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokKind,
    /// The text as typed (quotes removed, `""` unescaped).
    raw: String,
    /// `fold(raw)`.
    folded: String,
    /// 1-based character position of the first character.
    pos: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Logic {
    And,
    Or,
    Not,
}

impl Logic {
    fn name(self) -> &'static str {
        match self {
            Logic::And => "AND",
            Logic::Or => "OR",
            Logic::Not => "NOT",
        }
    }
}

/// Operators that take a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cmp {
    Has,
    Is,
    Greater,
    Less,
}

impl Cmp {
    fn name(self) -> &'static str {
        match self {
            Cmp::Has => "HAS",
            Cmp::Is => "IS",
            Cmp::Greater => "GREATER",
            Cmp::Less => "LESS",
        }
    }
}

/// Operators that may follow a field name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Cmp(Cmp),
    Missing,
    Present,
    During,
}

impl Token {
    fn logic(&self) -> Option<Logic> {
        if self.kind != TokKind::Word {
            return None;
        }
        match self.folded.as_str() {
            "and" => Some(Logic::And),
            "or" => Some(Logic::Or),
            "not" => Some(Logic::Not),
            _ => None,
        }
    }

    fn op(&self) -> Option<Op> {
        if self.kind != TokKind::Word {
            return None;
        }
        match self.folded.as_str() {
            "has" => Some(Op::Cmp(Cmp::Has)),
            "is" => Some(Op::Cmp(Cmp::Is)),
            "greater" => Some(Op::Cmp(Cmp::Greater)),
            "less" => Some(Op::Cmp(Cmp::Less)),
            "missing" => Some(Op::Missing),
            "present" => Some(Op::Present),
            "during" => Some(Op::During),
            _ => None,
        }
    }

    fn is_word(&self, folded: &str) -> bool {
        self.kind == TokKind::Word && self.folded == folded
    }
}

/// Splits `query` into tokens; also returns its length in characters.
fn tokenize(query: &str) -> Result<(Vec<Token>, usize), QueryError> {
    let is_space = |c: char| c.is_whitespace() || c.is_control();
    let mut tokens = Vec::new();
    let mut chars = query.chars().peekable();
    let mut count = 0usize;
    while let Some(c) = chars.next() {
        count += 1;
        let pos = count;
        match c {
            _ if is_space(c) => {}
            '(' | ')' => tokens.push(Token {
                kind: if c == '(' {
                    TokKind::Open
                } else {
                    TokKind::Close
                },
                raw: c.to_string(),
                folded: c.to_string(),
                pos,
            }),
            '"' => {
                let mut raw = String::new();
                let mut closed = false;
                while let Some(c) = chars.next() {
                    count += 1;
                    if c != '"' {
                        raw.push(if c.is_control() { ' ' } else { c });
                    } else if chars.peek() == Some(&'"') {
                        chars.next();
                        count += 1;
                        raw.push('"');
                    } else {
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    return Err(QueryError::UnclosedQuote { pos });
                }
                tokens.push(Token {
                    kind: TokKind::Quoted,
                    folded: fold(&raw),
                    raw,
                    pos,
                });
            }
            _ => {
                let mut raw = String::from(c);
                while let Some(&next) = chars.peek() {
                    if is_space(next) || matches!(next, '(' | ')' | '"') {
                        break;
                    }
                    raw.push(next);
                    chars.next();
                    count += 1;
                }
                tokens.push(Token {
                    kind: TokKind::Word,
                    folded: fold(&raw),
                    raw,
                    pos,
                });
            }
        }
    }
    Ok((tokens, count))
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Node {
    /// A plain word (FTS prefix term) or a quoted phrase; `term` is folded.
    Word {
        term: String,
        phrase: bool,
    },
    Pred {
        field: Field,
        test: Test,
    },
    Not(Box<Node>),
    And(Vec<Node>),
    Or(Vec<Node>),
}

impl Node {
    fn all(mut items: Vec<Node>) -> Node {
        if items.len() == 1 {
            if let Some(only) = items.pop() {
                return only;
            }
        }
        Node::And(items)
    }

    fn any(mut items: Vec<Node>) -> Node {
        if items.len() == 1 {
            if let Some(only) = items.pop() {
                return only;
            }
        }
        Node::Or(items)
    }
}

/// A predicate's test with its value already converted for the field.
#[derive(Debug, Clone, PartialEq)]
enum Test {
    /// Needle for `INSTR` (folded text, or the digits of a number).
    Has(String),
    Is(SqlValue),
    Greater(SqlValue),
    Less(SqlValue),
    Missing,
    Present,
    /// `DURING LAST …`: Unix time the value must be at or after.
    Since(i64),
}

/// Parses `query`; `None` when it holds no tokens.
fn parse(query: &str, now_unix: i64) -> Result<Option<Node>, QueryError> {
    let (tokens, chars) = tokenize(query)?;
    if tokens.is_empty() {
        return Ok(None);
    }
    let mut parser = Parser {
        toks: &tokens,
        i: 0,
        end: chars + 1,
        now: now_unix,
        terms: 0,
    };
    let node = parser.expr(0)?;
    // `expr` only stops early at a `)` that nothing opened.
    match parser.peek() {
        Some(extra) => Err(QueryError::UnmatchedParen { pos: extra.pos }),
        None => Ok(Some(node)),
    }
}

struct Parser<'a> {
    toks: &'a [Token],
    i: usize,
    /// Position reported for errors at the end of the input.
    end: usize,
    now: i64,
    terms: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a Token> {
        self.toks.get(self.i)
    }

    fn peek_at(&self, ahead: usize) -> Option<&'a Token> {
        self.toks.get(self.i.saturating_add(ahead))
    }

    /// Position of the next token, or of the end of the input.
    fn here(&self) -> usize {
        self.peek().map_or(self.end, |t| t.pos)
    }

    /// `expr := and ("OR" and)*`
    fn expr(&mut self, depth: usize) -> Result<Node, QueryError> {
        let mut items = vec![self.conjunction(depth)?];
        while let Some(or) = self.peek().filter(|t| t.logic() == Some(Logic::Or)) {
            self.i += 1;
            self.require_operand(Logic::Or, or.pos)?;
            items.push(self.conjunction(depth)?);
        }
        Ok(Node::any(items))
    }

    /// `and := unary (["AND"] unary)*`
    fn conjunction(&mut self, depth: usize) -> Result<Node, QueryError> {
        let mut items = vec![self.unary(depth)?];
        while let Some(tok) = self.peek() {
            match (tok.kind, tok.logic()) {
                (TokKind::Close, _) | (_, Some(Logic::Or)) => break,
                (_, Some(Logic::And)) => {
                    self.i += 1;
                    self.require_operand(Logic::And, tok.pos)?;
                }
                _ => {}
            }
            items.push(self.unary(depth)?);
        }
        Ok(Node::all(items))
    }

    /// Fails unless a term can start at the cursor (after `op` at `pos`).
    fn require_operand(&self, op: Logic, pos: usize) -> Result<(), QueryError> {
        match self.peek() {
            Some(t)
                if t.kind != TokKind::Close
                    && !matches!(t.logic(), Some(Logic::And | Logic::Or)) =>
            {
                Ok(())
            }
            _ => Err(QueryError::DanglingOperator { op: op.name(), pos }),
        }
    }

    /// `unary := "NOT" unary | "(" expr ")" | predicate | word`
    fn unary(&mut self, depth: usize) -> Result<Node, QueryError> {
        let Some(tok) = self.peek() else {
            return Err(QueryError::ExpectedKeyword {
                expected: "a search term",
                pos: self.end,
            });
        };
        match (tok.kind, tok.logic()) {
            (TokKind::Close, _) => Err(QueryError::UnmatchedParen { pos: tok.pos }),
            (_, Some(op @ (Logic::And | Logic::Or))) => Err(QueryError::DanglingOperator {
                op: op.name(),
                pos: tok.pos,
            }),
            (TokKind::Open, _) => {
                if depth >= MAX_DEPTH {
                    return Err(QueryError::TooComplex { pos: tok.pos });
                }
                self.i += 1;
                match self.peek() {
                    None => return Err(QueryError::UnclosedParen { pos: tok.pos }),
                    Some(next) if next.kind == TokKind::Close => {
                        return Err(QueryError::EmptyParens { pos: tok.pos })
                    }
                    Some(_) => {}
                }
                let inner = self.expr(depth + 1)?;
                match self.peek() {
                    Some(close) if close.kind == TokKind::Close => {
                        self.i += 1;
                        Ok(inner)
                    }
                    _ => Err(QueryError::UnclosedParen { pos: tok.pos }),
                }
            }
            (_, Some(Logic::Not)) => {
                if depth >= MAX_DEPTH {
                    return Err(QueryError::TooComplex { pos: tok.pos });
                }
                self.i += 1;
                self.require_operand(Logic::Not, tok.pos)?;
                Ok(Node::Not(Box::new(self.unary(depth + 1)?)))
            }
            _ => self.primary(),
        }
    }

    /// A predicate or a single word/phrase.
    fn primary(&mut self) -> Result<Node, QueryError> {
        let Some(first) = self.peek() else {
            return Err(QueryError::ExpectedKeyword {
                expected: "a search term",
                pos: self.end,
            });
        };
        self.terms += 1;
        if self.terms > MAX_TERMS {
            return Err(QueryError::TooComplex { pos: first.pos });
        }
        if let Some((field, op, span)) = self.field_ahead() {
            self.i += span;
            let op_pos = self.here();
            self.i += 1;
            return self.predicate(field, op, op_pos);
        }
        self.i += 1;
        Ok(Node::Word {
            term: first.folded.clone(),
            phrase: first.kind == TokKind::Quoted,
        })
    }

    /// If the cursor reads `field op`, returns the field, the operator and the
    /// number of tokens the field name spans.
    fn field_ahead(&self) -> Option<(Field, Op, usize)> {
        let first = self.peek()?;
        // Faz 46: `album true peak GREATER …` without quotes.
        if let (Some(second), Some(third), Some(op)) = (
            self.peek_at(1),
            self.peek_at(2),
            self.peek_at(3).and_then(Token::op),
        ) {
            let words = [first, second, third]
                .iter()
                .all(|t| t.kind == TokKind::Word);
            let name = format!("{} {} {}", first.folded, second.folded, third.folded);
            if let Some(field) = words.then(|| Field::lookup(&name)).flatten() {
                return Some((field, op, 3));
            }
        }
        // `album artist HAS …` / `last played DURING …` without quotes.
        if let (Some(second), Some(op)) = (self.peek_at(1), self.peek_at(2).and_then(Token::op)) {
            let words = first.kind == TokKind::Word && second.kind == TokKind::Word;
            let pair = format!("{} {}", first.folded, second.folded);
            if let Some(field) = words.then(|| Field::lookup(&pair)).flatten() {
                return Some((field, op, 2));
            }
        }
        let op = self.peek_at(1).and_then(Token::op)?;
        Field::lookup(&first.folded).map(|field| (field, op, 1))
    }

    /// The part after the field name; the operator is already consumed.
    fn predicate(&mut self, field: Field, op: Op, op_pos: usize) -> Result<Node, QueryError> {
        let test = match op {
            Op::Missing => Test::Missing,
            Op::Present => Test::Present,
            Op::During => self.during(field, op_pos)?,
            Op::Cmp(cmp) => {
                let value = match self.peek() {
                    Some(t)
                        if t.kind == TokKind::Quoted
                            || (t.kind == TokKind::Word && t.logic().is_none()) =>
                    {
                        t
                    }
                    _ => {
                        return Err(QueryError::MissingValue {
                            op: cmp.name(),
                            pos: op_pos,
                        })
                    }
                };
                self.i += 1;
                compare_test(field, cmp, value)?
            }
        };
        Ok(Node::Pred { field, test })
    }

    /// `"LAST" n ("DAY" | "DAYS" | "WEEK" | "WEEKS")` after `DURING`.
    fn during(&mut self, field: Field, op_pos: usize) -> Result<Test, QueryError> {
        if field.kind() != Kind::Time {
            return Err(QueryError::InvalidOperator {
                field: field.name(),
                op: "DURING",
                pos: op_pos,
            });
        }
        if !self.peek().is_some_and(|t| t.is_word("last")) {
            return Err(QueryError::ExpectedKeyword {
                expected: "LAST",
                pos: self.here(),
            });
        }
        self.i += 1;
        let Some(amount_tok) = self.peek().filter(|t| t.kind == TokKind::Word) else {
            return Err(QueryError::ExpectedNumber {
                field: field.name(),
                pos: self.here(),
            });
        };
        let amount_pos = amount_tok.pos;
        let amount = parse_number(&amount_tok.raw).map_err(|e| e.at(field, amount_pos))?;
        self.i += 1;
        let unit = match self.peek().filter(|t| t.kind == TokKind::Word) {
            Some(t) if t.is_word("day") || t.is_word("days") => DAY,
            Some(t) if t.is_word("week") || t.is_word("weeks") => 7 * DAY,
            _ => {
                return Err(QueryError::ExpectedKeyword {
                    expected: "DAYS or WEEKS",
                    pos: self.here(),
                })
            }
        };
        self.i += 1;
        let span = match amount {
            SqlValue::Int(n) if n >= 0 => n.checked_mul(unit),
            SqlValue::Real(x) if x >= 0.0 => {
                let secs = (x * unit as f64).round();
                // `as` saturates; the bound keeps the result exact.
                (secs < i64::MAX as f64).then_some(secs as i64)
            }
            _ => None,
        };
        span.and_then(|span| self.now.checked_sub(span))
            .map(Test::Since)
            .ok_or(QueryError::NumberOutOfRange { pos: amount_pos })
    }
}

/// Converts the value of `field cmp value` for the field's kind.
fn compare_test(field: Field, cmp: Cmp, value: &Token) -> Result<Test, QueryError> {
    if field == Field::Key && matches!(cmp, Cmp::Is | Cmp::Has) {
        // Keys are stored in the standard short form (`Am`): a value in another
        // notation matches the same key.
        if let Some(key) = crate::library::musickey::Key::parse(&value.raw) {
            let short = fold(&key.short());
            return Ok(match cmp {
                Cmp::Has => Test::Has(short),
                _ => Test::Is(SqlValue::Text(short)),
            });
        }
    }
    match field.kind() {
        Kind::Text | Kind::Date => {
            // Dates order by their raw text ("2015-03-01" > "2015"); the rest fold.
            let ordered = || {
                SqlValue::Text(if field.kind() == Kind::Date {
                    value.raw.clone()
                } else {
                    value.folded.clone()
                })
            };
            Ok(match cmp {
                Cmp::Has => Test::Has(value.folded.clone()),
                Cmp::Is => Test::Is(SqlValue::Text(value.folded.clone())),
                Cmp::Greater => Test::Greater(ordered()),
                Cmp::Less => Test::Less(ordered()),
            })
        }
        Kind::Number | Kind::Time => {
            let number = parse_number(&value.raw).map_err(|e| e.at(field, value.pos))?;
            Ok(match cmp {
                Cmp::Has => Test::Has(value.raw.strip_prefix('+').unwrap_or(&value.raw).to_owned()),
                Cmp::Is => Test::Is(number),
                Cmp::Greater => Test::Greater(number),
                Cmp::Less => Test::Less(number),
            })
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NumError {
    Syntax,
    Range,
}

impl NumError {
    fn at(self, field: Field, pos: usize) -> QueryError {
        match self {
            NumError::Syntax => QueryError::ExpectedNumber {
                field: field.name(),
                pos,
            },
            NumError::Range => QueryError::NumberOutOfRange { pos },
        }
    }
}

/// Parses `[+-]digits[.digits]` (either side of the point may be empty, not
/// both). Exponents, `inf`, `nan`, hex and non-ASCII digits are rejected.
/// Integers that do not fit `i64` become reals.
fn parse_number(raw: &str) -> Result<SqlValue, NumError> {
    let body = raw.strip_prefix(['+', '-']).unwrap_or(raw);
    let (int_part, frac_part) = match body.split_once('.') {
        Some((int_part, frac_part)) => (int_part, Some(frac_part)),
        None => (body, None),
    };
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let has_digits = !int_part.is_empty() || frac_part.is_some_and(|f| !f.is_empty());
    if !has_digits || !digits(int_part) || !frac_part.is_none_or(digits) {
        return Err(NumError::Syntax);
    }
    if frac_part.is_none() {
        if let Ok(n) = raw.parse::<i64>() {
            return Ok(SqlValue::Int(n));
        }
    }
    match raw.parse::<f64>() {
        Ok(x) if x.is_finite() => Ok(SqlValue::Real(x)),
        _ => Err(NumError::Range),
    }
}

// ---------------------------------------------------------------------------
// SQL generation
// ---------------------------------------------------------------------------

/// Binding strength of a fragment's top-level operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Prec {
    Or,
    And,
    Not,
    /// Comparisons, `IN`, function calls: safe as an `AND`/`OR` operand.
    Cmp,
}

#[derive(Debug)]
struct Sql {
    text: String,
    params: Vec<SqlValue>,
    prec: Prec,
    /// Whether the expression can evaluate to NULL (matters under `NOT`).
    nullable: bool,
    stats: bool,
}

#[derive(Debug)]
enum Frag {
    /// A condition known up front: `true` matches every track.
    Const(bool),
    Sql(Sql),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FtsKind {
    Term,
    And,
    Or,
}

/// An FTS5 query expression for pure-word subtrees.
#[derive(Debug)]
enum Fts {
    /// No constraint (only ignorable words): matches every track.
    All,
    Expr(String, FtsKind),
}

/// A generated subtree: pure words stay FTS until they meet anything else,
/// so neighbouring words share one `MATCH`.
enum Out {
    Words(Fts),
    Frag(Frag),
}

fn generate(node: &Node) -> Out {
    match node {
        Node::Word { term, phrase } => Out::Words(fts_term(term, *phrase)),
        Node::Pred { field, test } => Out::Frag(predicate_sql(*field, test)),
        Node::Not(inner) => Out::Frag(negate(into_frag(generate(inner)))),
        Node::And(items) => group(items, true),
        Node::Or(items) => group(items, false),
    }
}

fn into_frag(out: Out) -> Frag {
    match out {
        Out::Words(fts) => fts_frag(fts),
        Out::Frag(frag) => frag,
    }
}

/// Generates an `AND` (`and == true`) or `OR` group, merging all word
/// children into one FTS expression at the position of the first of them.
fn group(items: &[Node], and: bool) -> Out {
    let mut words = Vec::new();
    let mut parts: Vec<Option<Frag>> = Vec::with_capacity(items.len());
    for item in items {
        match generate(item) {
            Out::Words(fts) => {
                if words.is_empty() {
                    parts.push(None);
                }
                words.push(fts);
            }
            Out::Frag(frag) => parts.push(Some(frag)),
        }
    }
    if parts.len() == 1 && !words.is_empty() {
        return Out::Words(fts_join(words, and));
    }
    let mut words_frag = (!words.is_empty()).then(|| fts_frag(fts_join(words, and)));
    let frags = parts
        .into_iter()
        .filter_map(|part| part.or_else(|| words_frag.take()))
        .collect();
    Out::Frag(join(frags, and))
}

/// Joins fragments with `AND`/`OR`, folding constants away.
fn join(parts: Vec<Frag>, and: bool) -> Frag {
    let mut sqls = Vec::with_capacity(parts.len());
    for part in parts {
        match part {
            // TRUE is neutral in AND and absorbing in OR; FALSE the reverse.
            Frag::Const(value) if value == and => {}
            Frag::Const(value) => return Frag::Const(value),
            Frag::Sql(sql) => sqls.push(sql),
        }
    }
    if sqls.len() <= 1 {
        return sqls.pop().map_or(Frag::Const(and), Frag::Sql);
    }
    let (sep, prec) = if and {
        (" AND ", Prec::And)
    } else {
        (" OR ", Prec::Or)
    };
    let mut out = Sql {
        text: String::new(),
        params: Vec::new(),
        prec,
        nullable: false,
        stats: false,
    };
    for (k, sql) in sqls.into_iter().enumerate() {
        if k > 0 {
            out.text.push_str(sep);
        }
        // OR inside AND needs parentheses; AND inside OR gets them for clarity.
        let wrap = if and {
            sql.prec == Prec::Or
        } else {
            sql.prec == Prec::And
        };
        if wrap {
            out.text.push('(');
            out.text.push_str(&sql.text);
            out.text.push(')');
        } else {
            out.text.push_str(&sql.text);
        }
        out.params.extend(sql.params);
        out.nullable |= sql.nullable;
        out.stats |= sql.stats;
    }
    Frag::Sql(out)
}

/// `NOT`, treating a NULL operand as false so the result is never NULL.
fn negate(frag: Frag) -> Frag {
    match frag {
        Frag::Const(value) => Frag::Const(!value),
        Frag::Sql(sql) => Frag::Sql(Sql {
            text: if sql.nullable {
                format!("NOT IFNULL({}, 0)", sql.text)
            } else {
                format!("NOT ({})", sql.text)
            },
            params: sql.params,
            prec: Prec::Not,
            nullable: false,
            stats: sql.stats,
        }),
    }
}

/// One FTS5 term: `"word"*` (prefix) or `"a phrase"`, quotes doubled.
fn fts_term(term: &str, phrase: bool) -> Fts {
    if !term.chars().any(char::is_alphanumeric) {
        return Fts::All;
    }
    let mut text = String::with_capacity(term.len() + 3);
    text.push('"');
    for c in term.chars() {
        if c == '"' {
            text.push('"');
        }
        text.push(c);
    }
    text.push('"');
    if !phrase {
        text.push('*');
    }
    Fts::Expr(text, FtsKind::Term)
}

fn fts_join(items: Vec<Fts>, and: bool) -> Fts {
    let mut parts = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Fts::All if and => {}
            Fts::All => return Fts::All,
            Fts::Expr(text, kind) => parts.push((text, kind)),
        }
    }
    if parts.len() <= 1 {
        return parts
            .pop()
            .map_or(Fts::All, |(text, kind)| Fts::Expr(text, kind));
    }
    let (sep, kind, wrapped) = if and {
        (" AND ", FtsKind::And, FtsKind::Or)
    } else {
        (" OR ", FtsKind::Or, FtsKind::And)
    };
    let mut text = String::new();
    for (k, (part, part_kind)) in parts.into_iter().enumerate() {
        if k > 0 {
            text.push_str(sep);
        }
        if part_kind == wrapped {
            text.push('(');
            text.push_str(&part);
            text.push(')');
        } else {
            text.push_str(&part);
        }
    }
    Fts::Expr(text, kind)
}

fn fts_frag(fts: Fts) -> Frag {
    match fts {
        Fts::All => Frag::Const(true),
        Fts::Expr(text, _) => Frag::Sql(Sql {
            text: FTS_SQL.to_owned(),
            params: vec![SqlValue::Text(text)],
            prec: Prec::Cmp,
            nullable: false,
            stats: false,
        }),
    }
}

fn predicate_sql(field: Field, test: &Test) -> Frag {
    let col = field.sql();
    let text_like = matches!(field.kind(), Kind::Text | Kind::Date);
    let leaf = |text: String, params: Vec<SqlValue>, prec: Prec, nullable: bool| {
        Frag::Sql(Sql {
            text,
            params,
            prec,
            nullable,
            stats: field.uses_stats(),
        })
    };
    let nullable = field.nullable();
    match test {
        Test::Has(needle) => {
            let haystack = if text_like {
                format!("lfold({col})")
            } else {
                format!("CAST({col} AS TEXT)")
            };
            let params = vec![SqlValue::Text(needle.clone())];
            leaf(
                format!("INSTR({haystack}, ?) > 0"),
                params,
                Prec::Cmp,
                nullable,
            )
        }
        Test::Is(value) if text_like => text_equals(field, value),
        Test::Is(value) => leaf(
            format!("{col} = ?"),
            vec![value.clone()],
            Prec::Cmp,
            nullable,
        ),
        Test::Greater(value) => {
            let lhs = ordered_col(field);
            leaf(
                format!("{lhs} > ?"),
                vec![value.clone()],
                Prec::Cmp,
                nullable,
            )
        }
        Test::Less(value) if text_like => {
            // An empty string sorts first but is "missing", not "less".
            let lhs = ordered_col(field);
            let text = format!("{col} <> '' AND {lhs} < ?");
            leaf(text, vec![value.clone()], Prec::And, nullable)
        }
        Test::Less(value) => leaf(
            format!("{col} < ?"),
            vec![value.clone()],
            Prec::Cmp,
            nullable,
        ),
        Test::Missing => match field.kind() {
            Kind::Text | Kind::Date => {
                let text = format!("{col} IS NULL OR {col} = ''");
                leaf(text, Vec::new(), Prec::Or, false)
            }
            _ if matches!(field, Field::PlayCount | Field::SkipCount) => {
                leaf(format!("{col} = 0"), Vec::new(), Prec::Cmp, false)
            }
            _ => leaf(format!("{col} IS NULL"), Vec::new(), Prec::Cmp, false),
        },
        Test::Present => match field.kind() {
            Kind::Text | Kind::Date => {
                let text = format!("{col} IS NOT NULL AND {col} <> ''");
                leaf(text, Vec::new(), Prec::And, false)
            }
            _ if matches!(field, Field::PlayCount | Field::SkipCount) => {
                leaf(format!("{col} <> 0"), Vec::new(), Prec::Cmp, false)
            }
            _ => leaf(format!("{col} IS NOT NULL"), Vec::new(), Prec::Cmp, false),
        },
        Test::Since(since) => {
            let params = vec![SqlValue::Int(*since)];
            leaf(format!("{col} >= ?"), params, Prec::Cmp, nullable)
        }
    }
}

/// Folded equality; multi-value fields also match any single stored value.
/// The `track_values` lookups are uncorrelated `IN` subqueries, evaluated
/// once per statement, so they stay cheap without an index on
/// `track_values`.
fn text_equals(field: Field, value: &SqlValue) -> Frag {
    let col = field.sql();
    let mut text = format!("lfold({col}) = ?");
    let mut params = vec![value.clone()];
    let mut prec = Prec::Cmp;
    if let Some(values) = field.values_field() {
        text.push_str(" OR ");
        text.push_str(&values_match(values));
        params.push(value.clone());
        prec = Prec::Or;
        if field == Field::AlbumArtist {
            // The column falls back to the artist, so do the values.
            text.push_str(" OR (COALESCE(t.album_artist, '') = '' AND ");
            text.push_str(&values_match("artist"));
            text.push(')');
            params.push(value.clone());
        }
    }
    Frag::Sql(Sql {
        text,
        params,
        prec,
        nullable: field.nullable(),
        stats: field.uses_stats(),
    })
}

fn values_match(values_field: &str) -> String {
    format!(
        "t.id IN (SELECT v.track_id FROM track_values v \
         WHERE v.field = '{values_field}' AND lfold(v.value) = ?)"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::functions::FunctionFlags;
    use rusqlite::types::{Value, ValueRef};
    use rusqlite::{params, params_from_iter, Connection};
    use std::borrow::Cow;
    use std::time::{Duration, Instant};

    const NOW: i64 = 1_700_000_000;
    const FTS: &str = "t.id IN (SELECT rowid FROM tracks_fts WHERE tracks_fts MATCH ?)";

    fn days_ago(days: i64) -> i64 {
        NOW - days * DAY
    }

    fn text(s: &str) -> SqlValue {
        SqlValue::Text(s.to_owned())
    }

    fn int(n: i64) -> SqlValue {
        SqlValue::Int(n)
    }

    fn ok(query: &str) -> Compiled {
        compile(query, NOW).unwrap_or_else(|e| panic!("{query:?} failed: {e}"))
    }

    fn err(query: &str) -> QueryError {
        match compile(query, NOW) {
            Ok(c) => panic!("{query:?} compiled to {:?}", c.where_sql),
            Err(e) => e,
        }
    }

    /// Asserts the SQL and parameters `query` compiles to.
    fn sql(query: &str, where_sql: &str, params: &[SqlValue]) {
        let c = ok(query);
        assert_eq!(c.where_sql, where_sql, "{query:?}");
        assert_eq!(c.params, params, "{query:?}");
    }

    /// The parse tree as an s-expression.
    fn tree(query: &str) -> String {
        match parse(query, NOW) {
            Ok(Some(node)) => sexpr(&node),
            Ok(None) => "<empty>".to_owned(),
            Err(e) => format!("error: {e}"),
        }
    }

    fn sexpr(node: &Node) -> String {
        let list = |tag: &str, items: &[Node]| {
            let inner: Vec<String> = items.iter().map(sexpr).collect();
            format!("({tag} {})", inner.join(" "))
        };
        match node {
            Node::Word {
                term,
                phrase: false,
            } => term.clone(),
            Node::Word { term, phrase: true } => format!("\"{term}\""),
            Node::Pred { field, test } => format!("[{} {}]", field.name(), test_text(test)),
            Node::Not(inner) => format!("(not {})", sexpr(inner)),
            Node::And(items) => list("and", items),
            Node::Or(items) => list("or", items),
        }
    }

    fn test_text(test: &Test) -> String {
        match test {
            Test::Has(needle) => format!("has {needle:?}"),
            Test::Is(value) => format!("is {}", value_text(value)),
            Test::Greater(value) => format!("greater {}", value_text(value)),
            Test::Less(value) => format!("less {}", value_text(value)),
            Test::Missing => "missing".to_owned(),
            Test::Present => "present".to_owned(),
            Test::Since(time) => format!("since {time}"),
        }
    }

    fn value_text(value: &SqlValue) -> String {
        match value {
            SqlValue::Text(s) => format!("'{s}'"),
            SqlValue::Int(n) => n.to_string(),
            SqlValue::Real(x) => x.to_string(),
        }
    }

    // -----------------------------------------------------------------------
    // Test database: README §10.1 schema, the two SQL functions, sample rows.
    // -----------------------------------------------------------------------

    const SCHEMA: &str = "
        CREATE TABLE tracks(
          id INTEGER PRIMARY KEY, path TEXT NOT NULL COLLATE NOCASE, subsong INTEGER NOT NULL DEFAULT 0,
          size INTEGER, mtime INTEGER, added INTEGER, duration_ms INTEGER,
          codec TEXT, bitrate INTEGER, samplerate INTEGER, channels INTEGER, bits INTEGER, lossless INTEGER,
          title TEXT, artist TEXT, album_artist TEXT, album TEXT, date TEXT, year INTEGER, genre TEXT,
          track_no INTEGER, track_total INTEGER, disc_no INTEGER, disc_total INTEGER, comment TEXT,
          rg_track_gain REAL, rg_track_peak REAL, rg_album_gain REAL, rg_album_peak REAL,
          has_art INTEGER, has_lyrics INTEGER, in_library INTEGER NOT NULL DEFAULT 0, missing INTEGER NOT NULL DEFAULT 0,
          composer TEXT, bpm REAL, initial_key TEXT, true_peak REAL, lra REAL,
          album_true_peak REAL, album_lra REAL, UNIQUE(path, subsong));
        CREATE TABLE track_values(track_id INTEGER, field TEXT, value TEXT);
        CREATE TABLE stats(key TEXT PRIMARY KEY, play_count INTEGER, first_played INTEGER, last_played INTEGER, rating INTEGER, skip_count INTEGER NOT NULL DEFAULT 0);
        CREATE VIRTUAL TABLE tracks_fts USING fts5(title, artist, album_artist, album, genre, content='tracks', content_rowid='id');
        CREATE INDEX tracks_album ON tracks(album_artist, album, disc_no, track_no);
        CREATE INDEX tracks_genre ON tracks(genre);
        CREATE INDEX tracks_year ON tracks(year);
        CREATE INDEX tracks_path ON tracks(path);
    ";

    fn open_db() -> Connection {
        let conn = Connection::open_in_memory().expect("open database");
        let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
        conn.create_scalar_function("lfold", 1, flags, |ctx| {
            Ok(sql_text(ctx.get_raw(0)).map(|s| fold(&s)))
        })
        .expect("register lfold");
        conn.create_scalar_function("lfilename", 1, flags, |ctx| {
            Ok(sql_text(ctx.get_raw(0)).map(|s| file_name(&s).to_owned()))
        })
        .expect("register lfilename");
        conn.execute_batch(SCHEMA).expect("create schema");
        conn
    }

    /// The argument as text, borrowed from SQLite where possible (these
    /// functions run once per row, so a copy per call is measurable).
    fn sql_text(value: ValueRef<'_>) -> Option<Cow<'_, str>> {
        match value {
            ValueRef::Null => None,
            ValueRef::Integer(n) => Some(Cow::Owned(n.to_string())),
            ValueRef::Real(x) => Some(Cow::Owned(x.to_string())),
            ValueRef::Text(bytes) | ValueRef::Blob(bytes) => Some(String::from_utf8_lossy(bytes)),
        }
    }

    #[derive(Clone, Default)]
    struct Row {
        id: i64,
        path: &'static str,
        subsong: i64,
        title: Option<&'static str>,
        artist: Option<&'static str>,
        album_artist: Option<&'static str>,
        album: Option<&'static str>,
        date: Option<&'static str>,
        year: Option<i64>,
        genre: Option<&'static str>,
        track: Option<i64>,
        codec: Option<&'static str>,
        bitrate: Option<i64>,
        samplerate: Option<i64>,
        added: Option<i64>,
        comment: Option<&'static str>,
    }

    impl Row {
        fn new(id: i64, path: &'static str) -> Row {
            Row {
                id,
                path,
                ..Row::default()
            }
        }

        fn tags(
            mut self,
            title: &'static str,
            artist: &'static str,
            album: &'static str,
            genre: &'static str,
        ) -> Row {
            self.title = Some(title);
            self.artist = Some(artist);
            self.album = Some(album);
            self.genre = Some(genre);
            self
        }

        fn album_artist(mut self, name: &'static str) -> Row {
            self.album_artist = Some(name);
            self
        }

        fn date(mut self, date: &'static str, year: i64) -> Row {
            self.date = Some(date);
            self.year = Some(year);
            self
        }

        fn track(mut self, n: i64) -> Row {
            self.track = Some(n);
            self
        }

        fn tech(mut self, codec: &'static str, bitrate: i64, samplerate: i64) -> Row {
            self.codec = Some(codec);
            self.bitrate = Some(bitrate);
            self.samplerate = Some(samplerate);
            self
        }

        fn added(mut self, days: i64) -> Row {
            self.added = Some(days_ago(days));
            self
        }

        fn comment(mut self, comment: &'static str) -> Row {
            self.comment = Some(comment);
            self
        }

        fn subsong(mut self, n: i64) -> Row {
            self.subsong = n;
            self
        }
    }

    fn sample_rows() -> Vec<Row> {
        vec![
            Row::new(1, r"C:\Music\Sezen Aksu\Gülümse\01 İstanbul.flac")
                .tags("İstanbul", "Sezen Aksu", "Gülümse", "Pop")
                .date("1991", 1991)
                .track(1)
                .tech("FLAC", 900, 44_100)
                .added(400),
            Row::new(2, r"C:\Music\Mor ve Ötesi\Dünya Yalan Söylüyor\02 Işık.mp3")
                .tags("Işık", "Mor ve Ötesi", "Dünya Yalan Söylüyor", "Rock")
                .date("2004", 2004)
                .track(2)
                .tech("MP3", 320, 44_100)
                .added(3),
            Row::new(3, r"C:\Music\Tarkan\Karma\03 Ilık Ilık.m4a")
                .tags("ılık ılık", "Tarkan", "Karma", "Pop")
                .date("2001-07-01", 2001)
                .track(3)
                .tech("AAC", 256, 48_000)
                .added(10),
            Row::new(4, r"C:\Music\The Beatles\Help!\13 Yesterday.flac")
                .tags("Yesterday", "The Beatles", "Help!", "Rock; Pop")
                .album_artist("The Beatles")
                .date("1965-08-06", 1965)
                .track(13)
                .tech("FLAC", 1000, 44_100)
                .added(900),
            Row::new(5, r"C:\Music\The Beatles\Help!\01 Help!.flac")
                .tags("Help!", "The Beatles", "Help!", "Rock")
                .album_artist("The Beatles")
                .date("1965-08-06", 1965)
                .track(1)
                .tech("FLAC", 1000, 44_100)
                .added(900),
            Row::new(6, r"C:\Music\The Beatles\Abbey Road\01 Come Together.flac")
                .tags("Come Together", "The Beatles", "Abbey Road", "Rock")
                .album_artist("The Beatles")
                .date("1969-09-26", 1969)
                .track(1)
                .tech("FLAC", 950, 44_100)
                .added(800),
            Row::new(
                7,
                r"C:\Music\The Beatles\Abbey Road\07 Here Comes the Sun.flac",
            )
            .tags("Here Comes the Sun", "The Beatles", "Abbey Road", "Rock")
            .album_artist("The Beatles")
            .date("1969-09-26", 1969)
            .track(7)
            .tech("FLAC", 950, 44_100)
            .added(800)
            .comment("Remastered 2009"),
            Row::new(
                8,
                r"C:\Music\Queen\A Night at the Opera\11 Bohemian Rhapsody.mp3",
            )
            .tags("Bohemian Rhapsody", "Queen", "A Night at the Opera", "Rock")
            .album_artist("Queen")
            .date("1975", 1975)
            .track(11)
            .tech("MP3", 320, 44_100)
            .added(700),
            // Two artists, no album artist tag: the album artist falls back.
            Row::new(9, r"C:\Music\Queen\Hot Space\11 Under Pressure.mp3")
                .tags("Under Pressure", "Queen; David Bowie", "Hot Space", "Rock")
                .date("1982", 1982)
                .track(11)
                .tech("MP3", 256, 44_100)
                .added(600),
            Row::new(10, r"C:\Music\David Bowie\Heroes\03 Heroes.flac")
                .tags("Heroes", "David Bowie", "\"Heroes\"", "Rock")
                .album_artist("David Bowie")
                .date("1977", 1977)
                .track(3)
                .tech("FLAC", 880, 44_100)
                .added(500),
            Row::new(11, r"C:\Music\Miles Davis\Kind of Blue\01 So What.flac")
                .tags("So What", "Miles Davis", "Kind of Blue", "Jazz")
                .date("1959", 1959)
                .track(1)
                .tech("FLAC", 2100, 96_000)
                .added(30),
            Row::new(
                12,
                r"C:\Music\Miles Davis\Kind of Blue\03 Blue in Green.flac",
            )
            .tags(
                "Blue in Green",
                "Miles Davis; Bill Evans",
                "Kind of Blue",
                "Jazz",
            )
            .album_artist("Miles Davis")
            .date("1959", 1959)
            .track(3)
            .tech("FLAC", 2050, 96_000)
            .added(30),
            Row::new(13, r"C:\Music\Dave Brubeck\Time Out\03 Take Five.m4a")
                .tags("Take Five", "The Dave Brubeck Quartet", "Time Out", "Jazz")
                .date("1959", 1959)
                .track(3)
                .tech("ALAC", 1100, 44_100)
                .added(25),
            Row {
                year: None,
                date: None,
                ..Row::new(
                    14,
                    r"C:\Music\Debussy\Suite bergamasque\03 Clair de Lune.opus",
                )
                .tags(
                    "Clair de Lune",
                    "Claude Debussy",
                    "Suite bergamasque",
                    "Classical",
                )
                .track(3)
                .tech("Opus", 160, 48_000)
                .added(20)
            },
            Row::new(15, r"C:\Music\Fiktiv\Stadt\01 Straßenbahn.flac")
                .tags("Straßenbahn", "Fiktiv", "Stadt", "Electronic")
                .date("2010", 2010)
                .track(1)
                .tech("FLAC", 700, 44_100)
                .added(15),
            Row::new(16, r"C:\Music\Greek\Taxidi\01 Odysseas.mp3")
                .tags("ΟΔΥΣΣΕΑΣ", "Ελληνική Μπάντα", "Ταξίδι", "Folk")
                .date("2012", 2012)
                .track(1)
                .tech("MP3", 192, 44_100)
                .added(14),
            // Untagged: NULL everywhere except the artist.
            Row {
                artist: Some("Unknown Artist"),
                ..Row::new(17, r"C:\Music\Unsorted\track17.wav")
                    .tech("WAV", 1411, 44_100)
                    .added(2)
            },
            // Empty strings instead of NULLs.
            Row {
                title: Some(""),
                artist: Some(""),
                album_artist: Some(""),
                album: Some(""),
                date: Some(""),
                genre: Some(""),
                comment: Some(""),
                ..Row::new(18, r"C:\Music\Unsorted\track18.wav")
                    .tech("WAV", 1411, 44_100)
                    .added(1)
            },
            Row::new(19, r"C:\Music\Various\Now 2001\04 One More Time.mp3")
                .tags("One More Time", "Daft Punk", "Now 2001", "Electronic")
                .album_artist("Various Artists")
                .date("2000-11-13", 2000)
                .track(4)
                .tech("MP3", 192, 44_100)
                .added(200),
            Row::new(20, r"C:\Music\Daft Punk\Homework\07 Around the World.flac")
                .tags("Around the World", "Daft Punk", "Homework", "Electronic")
                .album_artist("Daft Punk")
                .date("1997", 1997)
                .track(7)
                .tech("FLAC", 900, 44_100)
                .added(200),
            Row::new(
                21,
                r"C:\Music\Pat Benatar\Live from Earth\10 Love Is a Battlefield.mp3",
            )
            .tags(
                "Love Is a Battlefield",
                "Pat Benatar",
                "Live from Earth",
                "Rock",
            )
            .date("1983", 1983)
            .track(10)
            .tech("MP3", 320, 44_100)
            .added(100),
            Row::new(22, r"C:\Music\Haddaway\The Album\02 What Is Love.mp3")
                .tags("What Is Love", "Haddaway", "The Album", "Dance")
                .date("1993", 1993)
                .track(2)
                .tech("MP3", 320, 44_100)
                .added(6),
            Row::new(
                23,
                r"C:\Music\Elvis Costello\My Aim Is True\02 Less Than Zero.flac",
            )
            .tags("Less Than Zero", "Elvis Costello", "My Aim Is True", "Rock")
            .date("1977", 1977)
            .track(2)
            .tech("FLAC", 850, 44_100)
            .added(50),
            // Two CUE tracks of one image file.
            Row::new(24, r"C:\Music\Live\concert.flac")
                .subsong(1)
                .tags("Opening", "Live Band", "Concert", "Rock")
                .date("2020", 2020)
                .track(1)
                .tech("FLAC", 900, 44_100)
                .added(5),
            Row::new(25, r"C:\Music\Live\concert.flac")
                .subsong(2)
                .tags("Encore", "Live Band", "Concert", "Rock")
                .date("2020", 2020)
                .track(2)
                .tech("FLAC", 900, 44_100)
                .added(5),
            Row::new(26, r"C:\Music\Led Zeppelin\IV\04 Rock and Roll.flac")
                .tags("Rock and Roll", "Led Zeppelin", "IV", "Rock")
                .date("1971", 1971)
                .track(4)
                .tech("FLAC", 900, 44_100)
                .added(300),
            Row::new(27, r"C:\Music\Herbie Hancock\Future Shock\01 Rockit.mp3")
                .tags("Rockit", "Herbie Hancock", "Future Shock", "Jazz")
                .date("1983", 1983)
                .track(1)
                .tech("MP3", 320, 44_100)
                .added(300),
            Row::new(
                28,
                r"C:\Music\Lynyrd Skynyrd\Pronounced\07 Tuesday's Gone.mp3",
            )
            .tags("Tuesday's Gone", "Lynyrd Skynyrd", "Pronounced", "Rock")
            .date("1973", 1973)
            .track(7)
            .tech("MP3", 256, 44_100)
            .added(250),
            Row::new(29, r"C:\Music\AC-DC\Back in Black\06 Back in Black.flac")
                .tags("Back in Black", "AC/DC", "Back in Black", "Hard Rock")
                .album_artist("AC/DC")
                .date("1980", 1980)
                .track(6)
                .tech("FLAC", 950, 44_100)
                .added(240),
            Row::new(30, r"C:\Music\Barış Manço\Dağlar Dağlar\05 Çiçek.mp3")
                .tags("Çiçek", "Barış Manço", "Dağlar Dağlar", "Anadolu Rock")
                .date("1970", 1970)
                .track(5)
                .tech("MP3", 192, 44_100)
                .added(45),
        ]
    }

    fn insert_row(conn: &Connection, row: &Row) {
        conn.execute(
            "INSERT INTO tracks(id, path, subsong, added, codec, bitrate, samplerate, title, artist,
                                album_artist, album, date, year, genre, track_no, comment, in_library)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, 1)",
            params![
                row.id,
                row.path,
                row.subsong,
                row.added,
                row.codec,
                row.bitrate,
                row.samplerate,
                row.title,
                row.artist,
                row.album_artist,
                row.album,
                row.date,
                row.year,
                row.genre,
                row.track,
                row.comment
            ],
        )
        .expect("insert track");
        // The library indexes folded text (see `fold`).
        let folded = |value: Option<&str>| value.map(fold);
        conn.execute(
            "INSERT INTO tracks_fts(rowid, title, artist, album_artist, album, genre)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                row.id,
                folded(row.title),
                folded(row.artist),
                folded(row.album_artist),
                folded(row.album),
                folded(row.genre)
            ],
        )
        .expect("insert fts");
    }

    fn sample_db() -> Connection {
        let conn = open_db();
        let rows = sample_rows();
        for row in &rows {
            insert_row(&conn, row);
        }
        let values = [
            (4, "genre", "Rock"),
            (4, "genre", "Pop"),
            (9, "artist", "Queen"),
            (9, "artist", "David Bowie"),
            (12, "artist", "Miles Davis"),
            (12, "artist", "Bill Evans"),
        ];
        for (id, field, value) in values {
            conn.execute(
                "INSERT INTO track_values(track_id, field, value) VALUES (?1, ?2, ?3)",
                params![id, field, value],
            )
            .expect("insert value");
        }
        // (track id, play count, days since last played, rating)
        let stats = [
            (1, 12, Some(1), Some(5)),
            (2, 3, Some(10), Some(4)),
            (4, 30, Some(2), Some(5)),
            (8, 7, Some(20), Some(3)),
            (11, 1, Some(40), None),
            (14, 0, None, Some(2)),
            (22, 5, Some(6), Some(0)),
            (25, 2, Some(1), None),
        ];
        let insert_stats =
            "INSERT INTO stats(key, play_count, last_played, rating) VALUES (?1, ?2, ?3, ?4)";
        for (id, plays, last, rating) in stats {
            let row = rows.iter().find(|r| r.id == id).expect("stats row");
            let key = format!("{}#{}", row.path, row.subsong);
            conn.execute(
                insert_stats,
                params![key, plays, last.map(days_ago), rating],
            )
            .expect("insert stats");
        }
        // Stats of a deleted file must not disturb anything.
        conn.execute(insert_stats, params![r"C:\Gone.mp3#0", 99, NOW, 5])
            .expect("insert orphan stats");
        conn
    }

    fn to_value(value: &SqlValue) -> Value {
        match value {
            SqlValue::Text(s) => Value::Text(s.clone()),
            SqlValue::Int(n) => Value::Integer(*n),
            SqlValue::Real(x) => Value::Real(*x),
        }
    }

    /// The statement shape the library uses; `order` may be empty.
    fn select_sql(where_sql: &str, order: &str) -> String {
        let mut sql = format!(
            "SELECT t.id FROM tracks t LEFT JOIN stats s ON s.key = t.path || '#' || t.subsong \
             WHERE {where_sql}"
        );
        if !order.is_empty() {
            sql.push_str(" ORDER BY ");
            sql.push_str(order);
        }
        sql
    }

    fn try_run(
        conn: &Connection,
        where_sql: &str,
        params: &[SqlValue],
        order: &str,
    ) -> rusqlite::Result<Vec<i64>> {
        let mut stmt = conn.prepare(&select_sql(where_sql, order))?;
        let rows = stmt.query_map(params_from_iter(params.iter().map(to_value)), |row| {
            row.get(0)
        })?;
        rows.collect()
    }

    /// Track ids matching `query` in the sample database, ascending.
    fn ids(conn: &Connection, query: &str) -> Vec<i64> {
        let c = ok(query);
        try_run(conn, &c.where_sql, &c.params, "t.id")
            .unwrap_or_else(|e| panic!("{query:?} -> {}: {e}", c.where_sql))
    }

    fn all_except(excluded: &[i64]) -> Vec<i64> {
        (1..=30).filter(|id| !excluded.contains(id)).collect()
    }

    const NONE: [i64; 0] = [];

    /// Faz 44: tempo compares as shown (whole BPM); keys match in any notation.
    #[test]
    fn tempo_and_key_fields() {
        let conn = sample_db();
        for (id, bpm, key) in [
            (1, Some(127.6), Some("Am")),
            (2, Some(128.4), Some("C")),
            (3, Some(90.0), Some("F#m")),
            (4, None, Some("Dorian")),
        ] {
            conn.execute(
                "UPDATE tracks SET bpm = ?2, initial_key = ?3 WHERE id = ?1",
                params![id, bpm, key],
            )
            .expect("update");
        }
        assert_eq!(ids(&conn, "bpm IS 128"), [1, 2]);
        assert_eq!(ids(&conn, "bpm GREATER 120"), [1, 2]);
        assert_eq!(ids(&conn, "bpm LESS 100"), [3]);
        assert_eq!(ids(&conn, "bpm PRESENT"), [1, 2, 3]);
        assert_eq!(ids(&conn, "bpm MISSING").len(), 27);
        assert_eq!(ids(&conn, "key IS \"A minor\""), [1]);
        assert_eq!(ids(&conn, "key IS 8A"), [1]);
        assert_eq!(ids(&conn, "key IS 1m"), [1]);
        assert_eq!(ids(&conn, "key IS am"), [1]);
        assert_eq!(ids(&conn, "key IS 8B"), [2]);
        assert_eq!(ids(&conn, "key IS \"F# minor\""), [3]);
        assert_eq!(ids(&conn, "key IS 11A"), [3]);
        assert_eq!(ids(&conn, "key IS dorian"), [4]);
        assert_eq!(ids(&conn, "key HAS m"), [1, 3]);
        assert_eq!(ids(&conn, "key PRESENT"), [1, 2, 3, 4]);
        assert_eq!(ids(&conn, "bpm GREATER 120 AND key IS 8A"), [1]);
        assert!(order_by("bpm", true).is_some());
        assert!(order_by("key", false).is_some());
    }

    /// Faz 46: true peak and loudness range compare as shown (0.01 dBTP, 0.1 LU);
    /// three-word field names need no quotes.
    #[test]
    fn loudness_fields() {
        let conn = sample_db();
        for (id, tp, lra, atp, alra) in [
            (1, Some(0.483), Some(6.43), Some(0.9), Some(8.0)),
            (2, Some(-1.204), Some(12.0), Some(0.9), Some(8.0)),
            (3, Some(-0.001), None, None, None),
        ] {
            conn.execute(
                "UPDATE tracks SET true_peak = ?2, lra = ?3, album_true_peak = ?4,
                 album_lra = ?5 WHERE id = ?1",
                params![id, tp, lra, atp, alra],
            )
            .expect("update");
        }
        assert_eq!(ids(&conn, "true peak GREATER 0"), [1]);
        assert_eq!(ids(&conn, "\"true peak\" LESS -1"), [2]);
        assert_eq!(ids(&conn, "true_peak IS 0.48"), [1]);
        assert_eq!(ids(&conn, "true peak IS 0"), [3]);
        assert_eq!(ids(&conn, "true peak IS -1.2"), [2]);
        assert_eq!(ids(&conn, "lra IS 6.4"), [1]);
        assert_eq!(ids(&conn, "lra GREATER 10"), [2]);
        assert_eq!(ids(&conn, "lra MISSING").len(), 28);
        assert_eq!(ids(&conn, "album true peak GREATER 0.5"), [1, 2]);
        assert_eq!(ids(&conn, "album_true_peak PRESENT"), [1, 2]);
        assert_eq!(ids(&conn, "album lra IS 8"), [1, 2]);
        assert_eq!(ids(&conn, "album lra IS 8 AND lra LESS 10"), [1]);
        // `album` alone is still a field: the third word is the value.
        assert_eq!(ids(&conn, "album true peak").len(), 0);
        assert!(order_by("true peak", true).is_some());
        assert!(order_by("album lra", false).is_some());
    }

    // -----------------------------------------------------------------------
    // Building blocks
    // -----------------------------------------------------------------------

    #[test]
    fn fold_lowercases_and_unifies_turkish_i() {
        assert_eq!(fold("Hello WORLD"), "hello world");
        assert_eq!(fold("İSTANBUL"), "istanbul");
        assert_eq!(fold("ıstanbul"), "istanbul");
        assert_eq!(fold("IŞIK"), "işik");
        assert_eq!(fold("Işık"), "işik");
        assert_eq!(fold("ILIK ılık"), "ilik ilik");
        assert_eq!(fold("I\u{307}stanbul"), "istanbul"); // decomposed İ
        assert_eq!(fold("i\u{307}"), "i"); // what plain lowercasing makes of İ
        assert_eq!(fold("\u{307}a"), "\u{307}a"); // dropped only right after an i
        assert_eq!(fold("ÇĞÖŞÜ"), "çğöşü");
        assert_eq!(fold("Straße STRASSE ẞ"), "strasse strasse ss");
        assert_eq!(fold("ΟΔΥΣΣΕΑΣ Οδυσσέας"), "οδυσσεασ οδυσσέασ");
        assert_eq!(fold(""), "");
        for s in [
            "İı\u{307}Iiİ\u{307}\u{307}x",
            "ΣΑΣ ς",
            "ßẞ",
            "ǅ Ǆ ǆ",
            "Ⅻ",
            "K Ω",
        ] {
            assert_eq!(fold(&fold(s)), fold(s), "{s:?}");
        }
    }

    /// `fold` written plainly, without the fast paths.
    fn reference_fold(s: &str) -> String {
        let mut out = String::new();
        let mut after_i = false;
        for c in s.chars() {
            if after_i && c == '\u{307}' {
                continue;
            }
            after_i = matches!(c, 'I' | 'İ' | 'ı' | 'i');
            match c {
                'I' | 'İ' | 'ı' | 'i' => out.push('i'),
                'ς' => out.push('σ'),
                'ß' | 'ẞ' => out.push_str("ss"),
                _ => out.extend(c.to_lowercase()),
            }
        }
        out
    }

    #[test]
    fn fold_fast_paths_match_the_reference() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let mut buf = b"kept".to_vec();
        for _ in 0..20_000 {
            let s: String = (0..rng.below(12)).map(|_| random_char(&mut rng)).collect();
            let folded = fold(&s);
            assert_eq!(folded, reference_fold(&s), "{s:?}");
            assert_eq!(fold(&folded), folded, "{s:?}");
            buf.truncate(4);
            fold_into(&s, &mut buf);
            assert_eq!(&buf[4..], folded.as_bytes(), "{s:?}");
        }
        assert_eq!(&buf[..4], b"kept");
    }

    #[test]
    fn file_name_is_the_last_path_component() {
        assert_eq!(file_name(r"C:\Music\Artist\01 Song.flac"), "01 Song.flac");
        assert_eq!(file_name("C:/Music/02 Song.mp3"), "02 Song.mp3");
        assert_eq!(file_name(r"\\server\share\x.ogg"), "x.ogg");
        assert_eq!(file_name("song.wav"), "song.wav");
        assert_eq!(file_name(r"C:\Music\"), "");
        assert_eq!(file_name(""), "");
    }

    #[test]
    fn tokenizer_counts_characters_and_unescapes_quotes() {
        let (tokens, len) = tokenize("İstanbul (\"a \"\"b\"\"\")x\"y\"\tz").expect("tokens");
        assert_eq!(len, 26);
        let summary: Vec<(TokKind, &str, usize)> = tokens
            .iter()
            .map(|t| (t.kind, t.raw.as_str(), t.pos))
            .collect();
        assert_eq!(
            summary,
            [
                (TokKind::Word, "İstanbul", 1),
                (TokKind::Open, "(", 10),
                (TokKind::Quoted, "a \"b\"", 11),
                (TokKind::Close, ")", 20),
                (TokKind::Word, "x", 21),
                (TokKind::Quoted, "y", 22),
                (TokKind::Word, "z", 26),
            ]
        );
        assert_eq!(tokens.first().map(|t| t.folded.as_str()), Some("istanbul"));
        // Control characters count as spaces, inside quotes too.
        let (tokens, len) = tokenize("a\u{0}b\u{7}\"c\u{0}d\"").expect("tokens");
        let raw: Vec<&str> = tokens.iter().map(|t| t.raw.as_str()).collect();
        assert_eq!((raw, len), (vec!["a", "b", "c d"], 9));
    }

    #[test]
    fn number_syntax_is_strict() {
        assert_eq!(parse_number("42"), Ok(int(42)));
        assert_eq!(parse_number("+42"), Ok(int(42)));
        assert_eq!(parse_number("-7"), Ok(int(-7)));
        assert_eq!(parse_number("007"), Ok(int(7)));
        assert_eq!(parse_number("1.5"), Ok(SqlValue::Real(1.5)));
        assert_eq!(parse_number(".5"), Ok(SqlValue::Real(0.5)));
        assert_eq!(parse_number("5."), Ok(SqlValue::Real(5.0)));
        assert_eq!(
            parse_number("99999999999999999999"),
            Ok(SqlValue::Real(1e20))
        );
        let bad = [
            "", "+", "-", ".", "+.", "1e5", "inf", "NaN", "0x10", "1_000", "1.2.3", "٣", "1,5",
            " 1", "--1",
        ];
        for s in bad {
            assert_eq!(parse_number(s), Err(NumError::Syntax), "{s:?}");
        }
        assert_eq!(parse_number(&"9".repeat(400)), Err(NumError::Range));
    }

    // -----------------------------------------------------------------------
    // Parsing
    // -----------------------------------------------------------------------

    #[test]
    fn empty_queries_match_everything() {
        let all = Compiled {
            where_sql: "1".to_owned(),
            params: Vec::new(),
            uses_stats: false,
        };
        for q in ["", "   ", "\t\r\n", "\u{0}"] {
            assert_eq!(ok(q), all, "{q:?}");
        }
        assert_eq!(tree("   "), "<empty>");
        assert_eq!(ids(&sample_db(), ""), all_except(&[]));
    }

    #[test]
    fn and_binds_tighter_than_or() {
        assert_eq!(tree("a OR b AND c"), "(or a (and b c))");
        assert_eq!(tree("a AND b OR c"), "(or (and a b) c)");
        assert_eq!(tree("a b OR c d"), "(or (and a b) (and c d))");
        assert_eq!(tree("a OR b c"), "(or a (and b c))");
        assert_eq!(tree("(a OR b) c"), "(and (or a b) c)");
        assert_eq!(tree("a AND (b OR (c d))"), "(and a (or b (and c d)))");
        assert_eq!(tree("((a))"), "a");
        assert_eq!(tree("NOT a b"), "(and (not a) b)");
        assert_eq!(tree("NOT (a b)"), "(not (and a b))");
        assert_eq!(tree("a OR NOT b"), "(or a (not b))");
        assert_eq!(tree("NOT NOT a"), "(not (not a))");
        // Keywords are case-insensitive, so lowercase and/or are operators.
        assert_eq!(tree("rock and roll"), "(and rock roll)");
        assert_eq!(tree("rock or roll"), "(or rock roll)");
        assert_eq!(tree("\"rock and roll\""), "\"rock and roll\"");
    }

    #[test]
    fn field_names_need_an_operator_to_start_a_predicate() {
        assert_eq!(tree("artist HAS x y"), "(and [artist has \"x\"] y)");
        assert_eq!(tree("artist"), "artist");
        assert_eq!(tree("album artist"), "(and album artist)");
        assert_eq!(tree("album artist IS x"), "[album artist is 'x']");
        assert_eq!(tree("\"Album  Artist\" IS x"), "[album artist is 'x']");
        assert_eq!(tree("album_artist IS x"), "[album artist is 'x']");
        assert_eq!(tree("album IS x"), "[album is 'x']");
        assert_eq!(tree("\"title\" HAS x"), "[title has \"x\"]");
        assert_eq!(tree("title \"HAS\" x"), "(and title \"has\" x)");
        assert_eq!(tree("title MISSING rock"), "(and [title missing] rock)");
        assert_eq!(tree("NOT comment PRESENT"), "(not [comment present])");
        assert_eq!(
            tree("last played DURING LAST 7 DAYS"),
            format!("[last played since {}]", days_ago(7))
        );
    }

    #[test]
    fn words_that_are_not_fields_stay_words() {
        assert_eq!(tree("what is love"), "(and what is love)");
        assert_eq!(tree("love is"), "(and love is)");
        assert_eq!(tree("nothing less"), "(and nothing less)");
        assert_eq!(tree("missing"), "missing");
        assert_eq!(tree("during last days"), "(and during last days)");
        assert_eq!(tree("artst IS x"), "(and artst is x)");
    }

    #[test]
    fn values_are_taken_literally() {
        assert_eq!(tree("title IS less"), "[title is 'less']");
        assert_eq!(tree("title IS genre"), "[title is 'genre']");
        assert_eq!(tree("title IS missing"), "[title is 'missing']");
        assert_eq!(tree("title IS \"and\""), "[title is 'and']");
        assert_eq!(tree("year GREATER 1999.5"), "[year greater 1999.5]");
        assert_eq!(tree("date GREATER 2015-03"), "[date greater '2015-03']");
        // Dates order by raw text; other text folds.
        assert_eq!(tree("Date LESS ABC"), "[date less 'ABC']");
        assert_eq!(tree("title LESS ABC"), "[title less 'abc']");
    }

    #[test]
    fn keywords_and_fields_are_case_insensitive_turkish_style() {
        assert_eq!(tree("TİTLE İS X"), "[title is 'x']");
        assert_eq!(tree("Genre ıs Pop"), "[genre is 'pop']");
        assert_eq!(
            tree("YEAR greater 1 aNd TİTLE mıssıng"),
            "(and [year greater 1] [title missing])"
        );
        assert_eq!(tree("a Or b"), "(or a b)");
        assert_eq!(tree("nOt a"), "(not a)");
    }

    // -----------------------------------------------------------------------
    // Generated SQL
    // -----------------------------------------------------------------------

    #[test]
    fn text_field_sql() {
        sql(
            "artist HAS Beat",
            "INSTR(lfold(t.artist), ?) > 0",
            &[text("beat")],
        );
        sql(
            "ARTIST has \"The BEAT\"",
            "INSTR(lfold(t.artist), ?) > 0",
            &[text("the beat")],
        );
        sql(
            "title IS Yesterday",
            "lfold(t.title) = ?",
            &[text("yesterday")],
        );
        sql("album IS Help!", "lfold(t.album) = ?", &[text("help!")]);
        sql("codec IS FLAC", "lfold(t.codec) = ?", &[text("flac")]);
        sql(
            "comment HAS remaster",
            "INSTR(lfold(t.comment), ?) > 0",
            &[text("remaster")],
        );
        sql("title GREATER M", "lfold(t.title) > ?", &[text("m")]);
        sql(
            "title LESS M",
            "(t.title <> '' AND lfold(t.title) < ?)",
            &[text("m")],
        );
        sql("title MISSING", "(t.title IS NULL OR t.title = '')", &[]);
        sql(
            "title PRESENT",
            "(t.title IS NOT NULL AND t.title <> '')",
            &[],
        );
        sql(
            "path HAS Music",
            "INSTR(lfold(t.path), ?) > 0",
            &[text("music")],
        );
        sql(
            "filename HAS 01",
            "INSTR(lfold(lfilename(t.path)), ?) > 0",
            &[text("01")],
        );
        sql(
            "filename IS \"01 So What.FLAC\"",
            "lfold(lfilename(t.path)) = ?",
            &[text("01 so what.flac")],
        );
        // lfilename(NULL) is NULL, so the field counts as nullable.
        sql(
            "NOT filename HAS x",
            "NOT IFNULL(INSTR(lfold(lfilename(t.path)), ?) > 0, 0)",
            &[text("x")],
        );
        sql(
            "filename GREATER m",
            "lfold(lfilename(t.path)) > ?",
            &[text("m")],
        );
        sql(
            "\"album artist\" HAS X",
            "INSTR(lfold(COALESCE(NULLIF(t.album_artist, ''), t.artist)), ?) > 0",
            &[text("x")],
        );
        sql("date IS 2015", "lfold(t.date) = ?", &[text("2015")]);
        sql("date GREATER 2015", "t.date > ?", &[text("2015")]);
        sql(
            "date LESS 2015-06",
            "(t.date <> '' AND t.date < ?)",
            &[text("2015-06")],
        );
        sql("date MISSING", "(t.date IS NULL OR t.date = '')", &[]);
        assert!(!ok("title IS x").uses_stats);
    }

    #[test]
    fn multi_value_is_also_checks_track_values() {
        sql(
            "artist IS \"The Beatles\"",
            "(lfold(t.artist) = ? OR t.id IN (SELECT v.track_id FROM track_values v \
             WHERE v.field = 'artist' AND lfold(v.value) = ?))",
            &[text("the beatles"), text("the beatles")],
        );
        sql(
            "genre IS Rock",
            "(lfold(t.genre) = ? OR t.id IN (SELECT v.track_id FROM track_values v \
             WHERE v.field = 'genre' AND lfold(v.value) = ?))",
            &[text("rock"), text("rock")],
        );
        sql(
            "\"album artist\" IS Queen",
            "(lfold(COALESCE(NULLIF(t.album_artist, ''), t.artist)) = ? \
             OR t.id IN (SELECT v.track_id FROM track_values v \
             WHERE v.field = 'album_artist' AND lfold(v.value) = ?) \
             OR (COALESCE(t.album_artist, '') = '' AND t.id IN (SELECT v.track_id \
             FROM track_values v WHERE v.field = 'artist' AND lfold(v.value) = ?)))",
            &[text("queen"), text("queen"), text("queen")],
        );
        // HAS stays a substring test on the (joined) column.
        sql(
            "genre HAS rock",
            "INSTR(lfold(t.genre), ?) > 0",
            &[text("rock")],
        );
    }

    #[test]
    fn numeric_field_sql() {
        sql("year IS 1965", "t.year = ?", &[int(1965)]);
        sql("year IS \"2001\"", "t.year = ?", &[int(2001)]);
        sql(
            "year GREATER 1999.5",
            "t.year > ?",
            &[SqlValue::Real(1999.5)],
        );
        sql("year LESS -5", "t.year < ?", &[int(-5)]);
        sql(
            "year HAS 19",
            "INSTR(CAST(t.year AS TEXT), ?) > 0",
            &[text("19")],
        );
        sql(
            "year HAS +7",
            "INSTR(CAST(t.year AS TEXT), ?) > 0",
            &[text("7")],
        );
        sql("year MISSING", "t.year IS NULL", &[]);
        sql("year PRESENT", "t.year IS NOT NULL", &[]);
        sql("tracknumber IS 3", "t.track_no = ?", &[int(3)]);
        sql("bitrate GREATER 320", "t.bitrate > ?", &[int(320)]);
        sql("samplerate IS 44100", "t.samplerate = ?", &[int(44_100)]);
        sql("added LESS 1700000000", "t.added < ?", &[int(NOW)]);
        assert!(!ok("year IS 1").uses_stats);
    }

    #[test]
    fn stats_field_sql() {
        let c = ok("rating IS 5");
        assert_eq!(c.where_sql, "NULLIF(s.rating, 0) = ?");
        assert!(c.uses_stats);
        sql("rating MISSING", "NULLIF(s.rating, 0) IS NULL", &[]);
        sql("rating PRESENT", "NULLIF(s.rating, 0) IS NOT NULL", &[]);
        sql(
            "playcount GREATER 10",
            "COALESCE(s.play_count, 0) > ?",
            &[int(10)],
        );
        sql("playcount MISSING", "COALESCE(s.play_count, 0) = 0", &[]);
        sql("playcount PRESENT", "COALESCE(s.play_count, 0) <> 0", &[]);
        sql("\"last played\" MISSING", "s.last_played IS NULL", &[]);
        for q in [
            "rating IS 5",
            "playcount MISSING",
            "last played PRESENT",
            "NOT rating IS 1",
            "year IS 1 OR rating IS 1",
            "rock (playcount IS 1 OR heart)",
        ] {
            assert!(ok(q).uses_stats, "{q}");
        }
        // `x OR -` is always true, so the stats reference is folded away.
        for q in [
            "year IS 1",
            "added DURING LAST 1 DAY",
            "rock",
            "",
            "rating IS 1 OR -",
            "rock (playcount IS 1 OR -)",
        ] {
            assert!(!ok(q).uses_stats, "{q}");
        }
        assert_eq!(ok("rock (playcount IS 1 OR -)").where_sql, FTS);
    }

    #[test]
    fn during_sql() {
        sql(
            "\"last played\" DURING LAST 7 DAYS",
            "s.last_played >= ?",
            &[int(days_ago(7))],
        );
        sql(
            "last played during last 1 day",
            "s.last_played >= ?",
            &[int(days_ago(1))],
        );
        sql(
            "last_played DURING LAST 3 DAYS",
            "s.last_played >= ?",
            &[int(days_ago(3))],
        );
        sql(
            "added DURING LAST 2 WEEKS",
            "t.added >= ?",
            &[int(days_ago(14))],
        );
        sql(
            "added DURING LAST 1 week",
            "t.added >= ?",
            &[int(days_ago(7))],
        );
        sql(
            "added DURING LAST 1.5 DAYS",
            "t.added >= ?",
            &[int(NOW - 129_600)],
        );
        sql("added DURING LAST 0 DAYS", "t.added >= ?", &[int(NOW)]);
        assert!(ok("\"last played\" DURING LAST 7 DAYS").uses_stats);
    }

    #[test]
    fn not_treats_unknown_as_false() {
        sql("NOT year IS 1", "NOT IFNULL(t.year = ?, 0)", &[int(1)]);
        sql(
            "NOT genre IS rock",
            "NOT IFNULL(lfold(t.genre) = ? OR t.id IN (SELECT v.track_id FROM track_values v \
             WHERE v.field = 'genre' AND lfold(v.value) = ?), 0)",
            &[text("rock"), text("rock")],
        );
        sql(
            "NOT (year IS 1 OR year IS 2)",
            "NOT IFNULL(t.year = ? OR t.year = ?, 0)",
            &[int(1), int(2)],
        );
        // Expressions that are never NULL need no IFNULL.
        sql(
            "NOT title MISSING",
            "NOT (t.title IS NULL OR t.title = '')",
            &[],
        );
        sql(
            "NOT playcount GREATER 3",
            "NOT (COALESCE(s.play_count, 0) > ?)",
            &[int(3)],
        );
        sql(
            "NOT path HAS x",
            "NOT (INSTR(lfold(t.path), ?) > 0)",
            &[text("x")],
        );
        sql("NOT rock", &format!("NOT ({FTS})"), &[text("\"rock\"*")]);
        sql(
            "NOT NOT rock",
            &format!("NOT (NOT ({FTS}))"),
            &[text("\"rock\"*")],
        );
    }

    #[test]
    fn words_share_one_fts_match() {
        sql("Beatles abbey", FTS, &[text("\"beatles\"* AND \"abbey\"*")]);
        sql("İSTANBUL", FTS, &[text("\"istanbul\"*")]);
        sql("\"Hey Jude\"", FTS, &[text("\"hey jude\"")]);
        sql("\"say \"\"hi\"\"\"", FTS, &[text("\"say \"\"hi\"\"\"")]);
        sql("a OR b", FTS, &[text("\"a\"* OR \"b\"*")]);
        sql(
            "a AND b OR c",
            FTS,
            &[text("(\"a\"* AND \"b\"*) OR \"c\"*")],
        );
        sql("(a OR b) c", FTS, &[text("(\"a\"* OR \"b\"*) AND \"c\"*")]);
        sql("a OR b c", FTS, &[text("\"a\"* OR (\"b\"* AND \"c\"*)")]);
        sql("AC/DC - &", FTS, &[text("\"ac/dc\"*")]);
        // FTS5 syntax in user words stays inert inside the quoted terms.
        sql(
            "title:x NEAR -y ^z",
            FTS,
            &[text("\"title:x\"* AND \"near\"* AND \"-y\"* AND \"^z\"*")],
        );
        sql("rock -", FTS, &[text("\"rock\"*")]);
        // Words without letters or digits impose no condition.
        sql("-", "1", &[]);
        sql("\"\"", "1", &[]);
        sql("\" \"", "1", &[]);
        sql("rock OR -", "1", &[]);
        sql("NOT -", "0", &[]);
    }

    #[test]
    fn mixed_queries_keep_parameter_order() {
        sql(
            "beatles year LESS 1966 help",
            &format!("({FTS} AND t.year < ?)"),
            &[text("\"beatles\"* AND \"help\"*"), int(1966)],
        );
        sql(
            "year LESS 1966 help",
            &format!("(t.year < ? AND {FTS})"),
            &[int(1966), text("\"help\"*")],
        );
        sql(
            "rock AND year GREATER 1990 OR jazz",
            &format!("(({FTS} AND t.year > ?) OR {FTS})"),
            &[text("\"rock\"*"), int(1990), text("\"jazz\"*")],
        );
        sql(
            "year IS 1 OR year IS 2 year IS 3",
            "(t.year = ? OR (t.year = ? AND t.year = ?))",
            &[int(1), int(2), int(3)],
        );
        sql(
            "(year IS 1 OR year IS 2) year IS 3",
            "((t.year = ? OR t.year = ?) AND t.year = ?)",
            &[int(1), int(2), int(3)],
        );
        sql(
            "(year IS 1 year IS 2) year IS 3",
            "(t.year = ? AND t.year = ? AND t.year = ?)",
            &[int(1), int(2), int(3)],
        );
    }

    #[test]
    fn where_sql_can_be_combined_with_and() {
        let db = sample_db();
        for q in [
            "title HAS love OR artist IS haddaway",
            "beatles OR queen year GREATER 1980",
            "title MISSING",
            "NOT genre IS rock",
            "rock",
        ] {
            let c = ok(q);
            let alone = try_run(&db, &c.where_sql, &c.params, "t.id").expect("alone");
            let wrapped = format!("t.id <> 4 AND {} AND t.missing = 0", c.where_sql);
            let combined = try_run(&db, &wrapped, &c.params, "t.id").expect("combined");
            let expected: Vec<i64> = alone.into_iter().filter(|&id| id != 4).collect();
            assert_eq!(combined, expected, "{q}");
        }
    }

    // -----------------------------------------------------------------------
    // Execution against the sample library
    // -----------------------------------------------------------------------

    #[test]
    fn words_match_turkish_text_however_it_is_typed() {
        let db = sample_db();
        for q in [
            "istanbul",
            "İSTANBUL",
            "ıstanbul",
            "Istanbul",
            "ISTANBUL",
            "İstan",
        ] {
            assert_eq!(ids(&db, q), [1], "{q}");
        }
        // `isik` also matches: FTS5 strips the cedilla on both sides.
        for q in ["ışık", "IŞIK", "işık", "Işık", "isik"] {
            assert_eq!(ids(&db, q), [2], "{q}");
        }
        for q in ["ılık", "ILIK", "ilik", "Ilık"] {
            assert_eq!(ids(&db, q), [3], "{q}");
        }
        for q in ["barış", "BARIŞ", "baris", "çiçek", "ÇİÇEK", "dağlar"] {
            assert_eq!(ids(&db, q), [30], "{q}");
        }
        assert_eq!(ids(&db, "straße"), [15]);
        assert_eq!(ids(&db, "STRASSE"), [15]);
        assert_eq!(ids(&db, "οδυσσεας"), [16]);
        assert_eq!(ids(&db, "ΟΔΥΣΣΕΑΣ"), [16]);
    }

    #[test]
    fn words_search_title_artist_album_and_genre() {
        let db = sample_db();
        assert_eq!(ids(&db, "beatles"), [4, 5, 6, 7]);
        assert_eq!(ids(&db, "bea"), [4, 5, 6, 7]);
        assert_eq!(ids(&db, "beatles help"), [4, 5]);
        assert_eq!(ids(&db, "queen"), [8, 9]);
        assert_eq!(ids(&db, "bowie"), [9, 10]);
        assert_eq!(ids(&db, "love"), [21, 22]);
        assert_eq!(ids(&db, "love is"), [21, 22]);
        assert_eq!(ids(&db, "what is love"), [22]);
        assert_eq!(ids(&db, "less than zero"), [23]);
        assert_eq!(ids(&db, "missing"), NONE);
        assert_eq!(ids(&db, "artist"), [17, 19]);
        let rock = [2, 4, 5, 6, 7, 8, 9, 10, 21, 23, 24, 25, 26, 27, 28, 29, 30];
        assert_eq!(ids(&db, "rock"), rock);
        let rock_word: Vec<i64> = rock.into_iter().filter(|&id| id != 27).collect();
        assert_eq!(ids(&db, "\"rock\""), rock_word); // no prefix match on "Rockit"
        assert_eq!(ids(&db, "rock and roll"), [26]);
        assert_eq!(ids(&db, "\"rock and roll\""), [26]);
        assert_eq!(ids(&db, "\"and roll\""), [26]);
        assert_eq!(ids(&db, "\"roll and rock\""), NONE);
        assert_eq!(ids(&db, "ac/dc"), [29]);
        assert_eq!(ids(&db, "tuesday's"), [28]);
        assert_eq!(ids(&db, "jazz OR classical"), [11, 12, 13, 14, 27]);
        assert_eq!(ids(&db, "-"), all_except(&[]));
    }

    #[test]
    fn text_field_predicates() {
        let db = sample_db();
        assert_eq!(ids(&db, "artist HAS beat"), [4, 5, 6, 7]);
        assert_eq!(ids(&db, "artist HAS \"the \""), [4, 5, 6, 7, 13]);
        assert_eq!(ids(&db, "title HAS IŞ"), [2]);
        assert_eq!(ids(&db, "title HAS \"ılık\""), [3]);
        assert_eq!(ids(&db, "title HAS İSTAN"), [1]);
        assert_eq!(ids(&db, "title IS \"ILIK ILIK\""), [3]);
        assert_eq!(ids(&db, "title IS işık"), [2]);
        assert_eq!(ids(&db, "title IS isik"), NONE); // predicates keep diacritics
        assert_eq!(ids(&db, "title HAS \"love is\""), [21]);
        assert_eq!(ids(&db, "title HAS ß"), [9, 15, 23]); // ß folds to ss
        assert_eq!(ids(&db, "album IS \"KIND OF BLUE\""), [11, 12]);
        assert_eq!(
            ids(&db, "codec IS flac"),
            [1, 4, 5, 6, 7, 10, 11, 12, 15, 20, 23, 24, 25, 26, 29]
        );
        assert_eq!(ids(&db, "codec IS OPUS"), [14]);
        assert_eq!(ids(&db, "comment HAS remastered"), [7]);
        assert_eq!(ids(&db, "comment PRESENT"), [7]);
        assert_eq!(ids(&db, "comment MISSING"), all_except(&[7]));
        assert_eq!(ids(&db, "title MISSING"), [17, 18]);
        assert_eq!(ids(&db, "title PRESENT"), all_except(&[17, 18]));
        assert_eq!(ids(&db, "album MISSING"), [17, 18]);
        assert_eq!(ids(&db, "artist GREATER t"), [3, 4, 5, 6, 7, 13, 16, 17]);
        assert_eq!(ids(&db, "title LESS b"), [20]); // the empty title is not "less"
        assert_eq!(ids(&db, "date GREATER 2015"), [24, 25]);
        assert_eq!(ids(&db, "date LESS 1960"), [11, 12, 13]);
        assert_eq!(ids(&db, "date IS 1959"), [11, 12, 13]);
        assert_eq!(ids(&db, "date HAS -08-"), [4, 5]);
        assert_eq!(ids(&db, "date MISSING"), [14, 17, 18]);
    }

    #[test]
    fn multi_value_fields_match_single_values() {
        let db = sample_db();
        assert_eq!(ids(&db, "artist IS queen"), [8, 9]);
        assert_eq!(ids(&db, "artist IS \"david bowie\""), [9, 10]);
        assert_eq!(ids(&db, "artist IS \"miles davis\""), [11, 12]);
        assert_eq!(ids(&db, "artist IS \"bill evans\""), [12]);
        assert_eq!(ids(&db, "artist IS \"queen; david bowie\""), [9]);
        assert_eq!(ids(&db, "artist IS miles"), NONE);
        assert_eq!(ids(&db, "genre IS pop"), [1, 3, 4]);
        assert_eq!(
            ids(&db, "genre IS rock"),
            [2, 4, 5, 6, 7, 8, 9, 10, 21, 23, 24, 25, 26, 28]
        );
        assert_eq!(
            ids(&db, "genre HAS rock"),
            [2, 4, 5, 6, 7, 8, 9, 10, 21, 23, 24, 25, 26, 28, 29, 30]
        );
        // Album artist: tag, else artist column, else artist values.
        assert_eq!(ids(&db, "\"album artist\" IS queen"), [8, 9]);
        assert_eq!(ids(&db, "\"album artist\" IS \"david bowie\""), [9, 10]);
        assert_eq!(ids(&db, "album artist IS \"miles davis\""), [11, 12]);
        assert_eq!(ids(&db, "album_artist IS \"bill evans\""), NONE);
        assert_eq!(ids(&db, "\"album artist\" IS \"various artists\""), [19]);
        assert_eq!(ids(&db, "\"album artist\" IS \"daft punk\""), [20]);
        assert_eq!(ids(&db, "album artist HAS punk"), [20]);
        assert_eq!(ids(&db, "\"album artist\" MISSING"), [18]);
    }

    #[test]
    fn numeric_field_predicates() {
        let db = sample_db();
        assert_eq!(ids(&db, "year IS 1965"), [4, 5]);
        assert_eq!(ids(&db, "year IS 1965.0"), [4, 5]);
        assert_eq!(ids(&db, "year GREATER 2004"), [15, 16, 24, 25]);
        assert_eq!(ids(&db, "year LESS 1960"), [11, 12, 13]);
        assert_eq!(
            ids(&db, "year HAS 19"),
            [1, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 20, 21, 22, 23, 26, 27, 28, 29, 30]
        );
        assert_eq!(ids(&db, "year MISSING"), [14, 17, 18]);
        assert_eq!(ids(&db, "year PRESENT"), all_except(&[14, 17, 18]));
        assert_eq!(ids(&db, "tracknumber IS 1"), [1, 5, 6, 11, 15, 16, 24, 27]);
        assert_eq!(ids(&db, "tracknumber GREATER 10"), [4, 8, 9]);
        assert_eq!(ids(&db, "bitrate GREATER 2000"), [11, 12]);
        assert_eq!(ids(&db, "bitrate LESS 200"), [14, 16, 19, 30]);
        assert_eq!(ids(&db, "samplerate IS 96000"), [11, 12]);
        assert_eq!(ids(&db, "samplerate GREATER 44100"), [3, 11, 12, 14]);
        let since = format!("added GREATER {}", days_ago(4));
        assert_eq!(ids(&db, &since), [2, 17, 18]);
    }

    #[test]
    fn stats_predicates() {
        let db = sample_db();
        let played = [1, 2, 4, 8, 11, 22, 25];
        assert_eq!(ids(&db, "rating IS 5"), [1, 4]);
        assert_eq!(ids(&db, "rating GREATER 3"), [1, 2, 4]);
        assert_eq!(ids(&db, "rating LESS 3"), [14]); // a stored 0 means unrated
        assert_eq!(ids(&db, "rating PRESENT"), [1, 2, 4, 8, 14]);
        assert_eq!(ids(&db, "rating MISSING"), all_except(&[1, 2, 4, 8, 14]));
        assert_eq!(ids(&db, "playcount GREATER 5"), [1, 4, 8]);
        assert_eq!(ids(&db, "playcount IS 0"), all_except(&played));
        assert_eq!(ids(&db, "playcount MISSING"), all_except(&played));
        assert_eq!(ids(&db, "playcount PRESENT"), played);
        assert_eq!(
            ids(&db, "playcount LESS 2"),
            all_except(&[1, 2, 4, 8, 22, 25])
        );
        // Only the second track of the CUE image was played (stats key path#2).
        assert_eq!(ids(&db, "playcount IS 2"), [25]);
        assert_eq!(ids(&db, "\"last played\" MISSING"), all_except(&played));
        let before = format!("\"last played\" LESS {}", days_ago(15));
        assert_eq!(ids(&db, &before), [8, 11]);
        assert_eq!(
            ids(&db, "playcount GREATER 0 OR rating PRESENT"),
            [1, 2, 4, 8, 11, 14, 22, 25]
        );
    }

    #[test]
    fn during_last_n_days() {
        let db = sample_db();
        let last_month = [2, 3, 11, 12, 13, 14, 15, 16, 17, 18, 22, 24, 25];
        assert_eq!(
            ids(&db, "\"last played\" DURING LAST 7 DAYS"),
            [1, 4, 22, 25]
        );
        assert_eq!(ids(&db, "last played DURING LAST 1 WEEK"), [1, 4, 22, 25]);
        assert_eq!(ids(&db, "last_played DURING LAST 2 DAYS"), [1, 4, 25]);
        assert_eq!(
            ids(&db, "added DURING LAST 7 DAYS"),
            [2, 17, 18, 22, 24, 25]
        );
        assert_eq!(ids(&db, "added DURING LAST 30 DAYS"), last_month);
        assert_eq!(
            ids(&db, "NOT added DURING LAST 30 DAYS"),
            all_except(&last_month)
        );
        assert_eq!(
            ids(
                &db,
                "rating GREATER 3 AND \"last played\" DURING LAST 7 DAYS"
            ),
            [1, 4]
        );
    }

    #[test]
    fn path_and_filename() {
        let db = sample_db();
        assert_eq!(ids(&db, r"path HAS \live\"), [24, 25]);
        assert_eq!(ids(&db, "path HAS music"), all_except(&[]));
        assert_eq!(ids(&db, "filename HAS music"), NONE);
        assert_eq!(ids(&db, "filename HAS concert"), [24, 25]);
        assert_eq!(ids(&db, "filename IS \"01 So What.flac\""), [11]);
        assert_eq!(ids(&db, "filename HAS .WAV"), [17, 18]);
        assert_eq!(ids(&db, "filename HAS İSTANBUL"), [1]);
        // Spans the last separator: in the path, not in the file name.
        assert_eq!(ids(&db, "path HAS \"blue\\01\""), [11]);
        assert_eq!(ids(&db, "filename HAS \"blue\\01\""), NONE);
        assert_eq!(ids(&db, "NOT filename HAS \"blue\\01\""), all_except(&[]));
        assert_eq!(ids(&db, "filename IS \"blue\\01 so what.flac\""), NONE);
    }

    #[test]
    fn boolean_logic() {
        let db = sample_db();
        assert_eq!(
            ids(&db, "beatles OR queen year GREATER 1980"),
            [4, 5, 6, 7, 9]
        );
        assert_eq!(ids(&db, "(beatles OR queen) year GREATER 1980"), [9]);
        assert_eq!(
            ids(
                &db,
                "beatles AND year GREATER 1966 OR queen AND year LESS 1980"
            ),
            [6, 7, 8]
        );
        assert_eq!(ids(&db, "beatles NOT help"), [6, 7]);
        assert_eq!(ids(&db, "NOT NOT beatles"), [4, 5, 6, 7]);
        assert_eq!(ids(&db, "jazz year LESS 1960 NOT \"take five\""), [11, 12]);
        assert_eq!(
            ids(
                &db,
                "rock AND NOT (genre IS rock OR genre IS \"hard rock\")"
            ),
            [27, 30]
        );
        assert_eq!(ids(&db, "title HAS love OR artist IS haddaway"), [21, 22]);
        // NOT keeps tracks whose value is unknown (NULL genre, year, title).
        assert_eq!(
            ids(&db, "NOT genre IS rock"),
            [1, 3, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 22, 27, 29, 30]
        );
        assert_eq!(
            ids(&db, "NOT year GREATER 1990"),
            all_except(&[1, 2, 3, 15, 16, 19, 20, 22, 24, 25])
        );
        assert_eq!(
            ids(&db, "NOT title HAS a"),
            all_except(&[1, 4, 8, 11, 13, 14, 15, 20, 21, 22, 23, 26, 28, 29])
        );
    }

    #[test]
    fn keywords_work_in_any_case() {
        let db = sample_db();
        assert_eq!(ids(&db, "TİTLE İS işık"), [2]);
        assert_eq!(ids(&db, "GENRE ıs pop"), [1, 3, 4]);
        assert_eq!(ids(&db, "yEaR gReAtEr 2004 AnD gEnRe Is ROCK"), [24, 25]);
        assert_eq!(ids(&db, "beatles oR queen"), [4, 5, 6, 7, 8, 9]);
        assert_eq!(ids(&db, "nOt beatles"), all_except(&[4, 5, 6, 7]));
        assert_eq!(ids(&db, "\"LAST PLAYED\" during last 1 Days"), [1, 25]);
    }

    // -----------------------------------------------------------------------
    // Errors and robustness
    // -----------------------------------------------------------------------

    #[test]
    fn errors_report_the_offending_position() {
        use QueryError as E;
        let dangling = |op, pos| E::DanglingOperator { op, pos };
        let cases = [
            ("\"rock", E::UnclosedQuote { pos: 1 }),
            ("title IS \"abc", E::UnclosedQuote { pos: 10 }),
            ("İİ \"x", E::UnclosedQuote { pos: 4 }),
            ("(rock", E::UnclosedParen { pos: 1 }),
            ("((rock)", E::UnclosedParen { pos: 1 }),
            ("rock (", E::UnclosedParen { pos: 6 }),
            ("rock)", E::UnmatchedParen { pos: 5 }),
            (")", E::UnmatchedParen { pos: 1 }),
            ("(a) b)", E::UnmatchedParen { pos: 6 }),
            ("()", E::EmptyParens { pos: 1 }),
            ("rock ( )", E::EmptyParens { pos: 6 }),
            ("rock AND", dangling("AND", 6)),
            ("AND rock", dangling("AND", 1)),
            ("rock OR", dangling("OR", 6)),
            ("or rock", dangling("OR", 1)),
            ("rock OR OR pop", dangling("OR", 6)),
            ("rock AND OR pop", dangling("AND", 6)),
            ("(rock OR) pop", dangling("OR", 7)),
            ("( AND rock)", dangling("AND", 3)),
            ("NOT", dangling("NOT", 1)),
            ("rock NOT", dangling("NOT", 6)),
            ("NOT AND rock", dangling("NOT", 1)),
            ("NOT )", dangling("NOT", 1)),
            ("🎵 and", dangling("AND", 3)),
            ("title HAS", E::MissingValue { op: "HAS", pos: 7 }),
            ("title IS AND x", E::MissingValue { op: "IS", pos: 7 }),
            ("title HAS (x)", E::MissingValue { op: "HAS", pos: 7 }),
            (
                "year greater",
                E::MissingValue {
                    op: "GREATER",
                    pos: 6,
                },
            ),
            (
                "year GREATER abc",
                E::ExpectedNumber {
                    field: "year",
                    pos: 14,
                },
            ),
            (
                "year IS 1e5",
                E::ExpectedNumber {
                    field: "year",
                    pos: 9,
                },
            ),
            (
                "rating IS five",
                E::ExpectedNumber {
                    field: "rating",
                    pos: 11,
                },
            ),
            (
                "bitrate LESS inf",
                E::ExpectedNumber {
                    field: "bitrate",
                    pos: 14,
                },
            ),
            (
                "playcount IS NaN",
                E::ExpectedNumber {
                    field: "playcount",
                    pos: 14,
                },
            ),
            (
                "year HAS 19x",
                E::ExpectedNumber {
                    field: "year",
                    pos: 10,
                },
            ),
            (
                "samplerate IS 0x10",
                E::ExpectedNumber {
                    field: "samplerate",
                    pos: 15,
                },
            ),
            (
                "title DURING LAST 7 DAYS",
                E::InvalidOperator {
                    field: "title",
                    op: "DURING",
                    pos: 7,
                },
            ),
            (
                "year DURING LAST 7 DAYS",
                E::InvalidOperator {
                    field: "year",
                    op: "DURING",
                    pos: 6,
                },
            ),
            (
                "added DURING 7 DAYS",
                E::ExpectedKeyword {
                    expected: "LAST",
                    pos: 14,
                },
            ),
            (
                "added DURING",
                E::ExpectedKeyword {
                    expected: "LAST",
                    pos: 13,
                },
            ),
            (
                "added DURING LAST",
                E::ExpectedNumber {
                    field: "added",
                    pos: 18,
                },
            ),
            (
                "added DURING LAST x DAYS",
                E::ExpectedNumber {
                    field: "added",
                    pos: 19,
                },
            ),
            (
                "added DURING LAST \"7\" DAYS",
                E::ExpectedNumber {
                    field: "added",
                    pos: 19,
                },
            ),
            (
                "added DURING LAST 7",
                E::ExpectedKeyword {
                    expected: "DAYS or WEEKS",
                    pos: 20,
                },
            ),
            (
                "added DURING LAST 7 MONTHS",
                E::ExpectedKeyword {
                    expected: "DAYS or WEEKS",
                    pos: 21,
                },
            ),
            ("added DURING LAST -1 DAYS", E::NumberOutOfRange { pos: 19 }),
            (
                "added DURING LAST 99999999999999999 WEEKS",
                E::NumberOutOfRange { pos: 19 },
            ),
        ];
        for (query, expected) in cases {
            let error = err(query);
            assert_eq!(error, expected, "{query:?}");
            assert_eq!(error.position(), expected.position());
        }
        let huge = format!("year IS 1{}", "0".repeat(400));
        assert_eq!(err(&huge), E::NumberOutOfRange { pos: 9 });
    }

    #[test]
    fn error_messages_are_short_and_positioned() {
        let cases = [
            ("\"rock", "unclosed quote at position 1"),
            ("(rock", "unclosed parenthesis at position 1"),
            ("rock)", "unmatched ')' at position 5"),
            ("()", "empty parentheses at position 1"),
            ("rock AND", "AND at position 6 needs a term on both sides"),
            ("NOT", "NOT at position 1 needs a term after it"),
            ("title HAS", "HAS at position 7 needs a value"),
            ("year GREATER abc", "year needs a number at position 14"),
            (
                "title DURING LAST 7 DAYS",
                "DURING cannot be used with title at position 7",
            ),
            ("added DURING 7 DAYS", "expected LAST at position 14"),
            (
                "added DURING LAST 7",
                "expected DAYS or WEEKS at position 20",
            ),
            (
                "added DURING LAST -1 DAYS",
                "number out of range at position 19",
            ),
        ];
        for (query, message) in cases {
            assert_eq!(err(query).to_string(), message, "{query:?}");
        }
        let too_deep = format!("{}x{}", "(".repeat(40), ")".repeat(40));
        assert_eq!(
            err(&too_deep).to_string(),
            "query too complex at position 33"
        );
        let boxed: Box<dyn std::error::Error> = Box::new(err("NOT"));
        assert_eq!(boxed.to_string(), "NOT at position 1 needs a term after it");
    }

    #[test]
    fn nesting_and_term_limits() {
        let db = sample_db();
        let nested = |n: usize| format!("{}rock{}", "(".repeat(n), ")".repeat(n));
        assert_eq!(ok(&nested(MAX_DEPTH)).params, [text("\"rock\"*")]);
        assert_eq!(
            err(&nested(MAX_DEPTH + 1)),
            QueryError::TooComplex { pos: MAX_DEPTH + 1 }
        );
        let nots = |n: usize| format!("{}rock", "NOT ".repeat(n));
        assert!(compile(&nots(MAX_DEPTH), NOW).is_ok());
        assert_eq!(
            err(&nots(MAX_DEPTH + 1)),
            QueryError::TooComplex {
                pos: 4 * MAX_DEPTH + 1
            }
        );
        // The deepest accepted nesting still runs (16 NOTs cancel out).
        let deep = format!("{}year IS 1959{}", "NOT (".repeat(16), ")".repeat(16));
        assert_eq!(ids(&db, &deep), [11, 12, 13]);
        // 256 terms are accepted and run, 257 are refused.
        let words = |n: usize| {
            (0..n)
                .map(|i| format!("w{i}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(ids(&db, &words(MAX_TERMS)), NONE);
        assert!(matches!(
            err(&words(MAX_TERMS + 1)),
            QueryError::TooComplex { .. }
        ));
        let predicates = (0..MAX_TERMS)
            .map(|i| format!("\"album artist\" IS a{i}"))
            .collect::<Vec<_>>()
            .join(" OR ");
        assert_eq!(ids(&db, &predicates), NONE);
        let mixed = (0..128)
            .map(|i| {
                if i % 2 == 0 {
                    format!("NOT year IS {i}")
                } else {
                    format!("(w{i} OR title MISSING)")
                }
            })
            .collect::<Vec<_>>()
            .join(" AND ");
        assert_eq!(ids(&db, &mixed), [17, 18]);
    }

    /// xorshift64: deterministic randomness for the fuzz test.
    struct Rng(u64);

    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next_u64() % n as u64) as usize
        }

        fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
            &items[self.below(items.len())]
        }
    }

    fn random_char(rng: &mut Rng) -> char {
        const SPECIAL: &[char] = &[
            '"', '"', '(', ')', ' ', '\t', '\n', 'İ', 'ı', 'I', 'i', '\u{307}', 'ş', 'ß', 'Σ', 'ς',
            '*', '-', '\'', '\\', ':', '^', '?', '🎵', '\u{0}', '\u{feff}', '\u{200b}',
        ];
        match rng.below(3) {
            0 => *rng.pick(SPECIAL),
            1 => char::from(b' ' + rng.below(95) as u8),
            _ => char::from_u32(rng.below(0x3_0000) as u32).unwrap_or('x'),
        }
    }

    /// Compiles `query`; valid output must run, errors must point inside it.
    fn check_fuzz_case(db: &Connection, query: &str) -> bool {
        match compile(query, NOW) {
            Ok(c) => {
                let placeholders = c.where_sql.matches('?').count();
                assert_eq!(placeholders, c.params.len(), "{query:?}");
                if let Err(e) = try_run(db, &c.where_sql, &c.params, "") {
                    panic!("{query:?} compiled to failing SQL {}: {e}", c.where_sql);
                }
                true
            }
            Err(e) => {
                let len = query.chars().count();
                assert!((1..=len + 1).contains(&e.position()), "{query:?}: {e}");
                assert!(!e.to_string().is_empty());
                false
            }
        }
    }

    #[test]
    fn fuzzed_input_never_panics_and_always_yields_valid_sql() {
        const PIECES: &[&str] = &[
            "artist",
            "Album",
            "album artist",
            "\"album artist\"",
            "album_artist",
            "last",
            "played",
            "\"last played\"",
            "title",
            "genre",
            "year",
            "rating",
            "playcount",
            "added",
            "date",
            "filename",
            "path",
            "comment",
            "codec",
            "bitrate",
            "samplerate",
            "tracknumber",
            "HAS",
            "is",
            "GREATER",
            "less",
            "MISSING",
            "present",
            "DURING",
            "LAST",
            "days",
            "WEEK",
            "AND",
            "or",
            "NOT",
            "(",
            ")",
            "\"",
            "\"\"",
            "\"x y\"",
            "rock",
            "İstanbul",
            "ı",
            "ş",
            "-",
            "*",
            "'",
            ":",
            "^",
            "NEAR",
            "7",
            "-3",
            "1.5",
            ".",
            "1e9",
            "99999999999999999999",
            "0x10",
            "🎵",
            "\u{307}",
            "a\"b",
            "%",
            "_",
            "\\",
            ";",
            "--",
            "/*",
            "?",
            "?1",
            "$x",
            "@y",
            ":z",
            "''",
            "NULL",
            "SELECT",
            "\t",
            "\u{0}",
        ];
        let db = sample_db();
        let mut rng = Rng(0x2545_F491_4F6C_DD1D);
        let mut compiled = 0;
        for round in 0..8000 {
            let query: String = if round % 2 == 0 {
                let mut q = String::new();
                for _ in 0..rng.below(10) {
                    q.push_str(rng.pick(PIECES));
                    if rng.below(4) != 0 {
                        q.push(' ');
                    }
                }
                q
            } else {
                (0..rng.below(16)).map(|_| random_char(&mut rng)).collect()
            };
            if check_fuzz_case(&db, &query) {
                compiled += 1;
            }
        }
        assert!(compiled > 2000, "only {compiled} fuzz cases compiled");
    }

    // -----------------------------------------------------------------------
    // Sorting
    // -----------------------------------------------------------------------

    #[test]
    fn field_names_round_trip() {
        assert_eq!(Field::ALL.map(Field::name), FIELD_NAMES);
        for name in FIELD_NAMES {
            for query in [
                format!("\"{name}\" PRESENT"),
                format!("{} MISSING", name.to_uppercase()),
                format!("{} MISSING", name.replace(' ', "_")),
            ] {
                assert!(
                    matches!(parse(&query, NOW), Ok(Some(Node::Pred { .. }))),
                    "{query}"
                );
            }
        }
    }

    #[test]
    fn order_by_covers_every_field() {
        let db = sample_db();
        for name in FIELD_NAMES.into_iter().chain(["random"]) {
            for descending in [false, true] {
                let expr = order_by(name, descending).unwrap_or_else(|| panic!("{name}"));
                let rows =
                    try_run(&db, "1", &[], &expr).unwrap_or_else(|e| panic!("{name}: {expr}: {e}"));
                assert_eq!(rows.len(), 30, "{name}");
            }
        }
        assert_eq!(
            order_by("year", false).as_deref(),
            Some(
                "t.year ASC, COALESCE(NULLIF(t.album_artist, ''), t.artist) COLLATE NOCASE, \
                 t.album COLLATE NOCASE, t.disc_no, t.track_no, t.path, t.subsong"
            )
        );
        assert!(order_by("Artist", true).is_some_and(|e| e.starts_with("lfold(t.artist) DESC, ")));
        assert_eq!(
            order_by("Album Artist", true),
            order_by("album_artist", true)
        );
        assert_eq!(order_by("RANDOM", true).as_deref(), Some("RANDOM()"));
        assert_eq!(order_by("nonsense", false), None);
        assert_eq!(order_by("", false), None);
        assert!(sort_uses_stats("rating"));
        assert!(sort_uses_stats("Last Played"));
        assert!(sort_uses_stats("playcount"));
        assert!(!sort_uses_stats("year"));
        assert!(!sort_uses_stats("random"));
        assert!(!sort_uses_stats("bogus"));
        // Outside SQL: the same expressions, the file name taken from the path.
        for name in FIELD_NAMES {
            let col = sort_column(name).unwrap_or_else(|| panic!("{name}"));
            let expr = if col.file_name {
                format!("lfilename({})", col.expr)
            } else {
                col.expr.to_owned()
            };
            let key = if col.folded {
                format!("lfold({expr})")
            } else {
                expr
            };
            assert!(
                order_by(name, false).is_some_and(|e| e.starts_with(&format!("{key} ASC, "))),
                "{name}"
            );
        }
        assert_eq!(
            sort_column("filename"),
            Some(SortColumn {
                expr: "t.path",
                folded: true,
                file_name: true
            })
        );
        assert!(sort_column("year").is_some_and(|c| !c.folded && !c.file_name));
        assert_eq!(sort_column("random"), None);
        assert_eq!(sort_column("bogus"), None);
        assert!(sort_is_random("Random") && !sort_is_random("rating"));
    }

    #[test]
    fn order_by_sorts_in_library_order() {
        let db = sample_db();
        let sorted = |field: &str, descending: bool| {
            let expr = order_by(field, descending).expect("sortable field");
            try_run(&db, "1", &[], &expr).expect("sorted query")
        };
        assert_eq!(sorted("playcount", true)[..3], [4, 1, 8]);
        // Equal ratings fall back to library order: Sezen Aksu before The Beatles.
        assert_eq!(sorted("rating", true)[..5], [1, 4, 2, 8, 14]);
        // NULL years first; ties by album artist, album, then track number.
        assert_eq!(sorted("year", false)[..8], [18, 14, 17, 11, 12, 13, 5, 4]);
        assert_eq!(sorted("added", true)[..2], [18, 17]);
        let by_title = sorted("title", false);
        assert_eq!(by_title[..3], [17, 18, 20]);
        // Folded keys: "ılık" and "İstanbul" sort among the i's, before "Işık".
        let at = |id: i64| by_title.iter().position(|&x| x == id);
        assert!(at(3) < at(1) && at(1) < at(2));
    }

    // -----------------------------------------------------------------------
    // Benchmark (README §10.3: ≤ 50 ms per keystroke at 150,000 tracks)
    // -----------------------------------------------------------------------

    fn title_case(word: &str) -> String {
        let mut chars = word.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().chain(chars).collect(),
            None => String::new(),
        }
    }

    fn ms(duration: Duration) -> f64 {
        duration.as_secs_f64() * 1000.0
    }

    #[test]
    #[ignore = "benchmark: cargo test --release -- --ignored --nocapture"]
    fn benchmark_150k_tracks() {
        const TRACKS: i64 = 150_000;
        const GENRES: &[&str] = &[
            "Rock",
            "Pop",
            "Jazz",
            "Classical",
            "Electronic",
            "Hip-Hop",
            "Metal",
            "Folk",
            "Blues",
            "Soul",
            "Reggae",
            "Country",
            "Punk",
            "Ambient",
            "Anadolu Rock",
            "Arabesk",
            "Türk Sanat Müziği",
            "Halk Müziği",
            "Hard Rock",
            "Dance",
        ];
        const REAL_WORDS: &[&str] = &[
            "love", "heart", "night", "day", "rain", "fire", "blue", "dream", "home", "road",
            "istanbul", "ışık", "gece", "aşk", "yol", "deniz", "güneş", "yıldız", "kalp", "rüya",
        ];
        const SYLLABLES: &[&str] = &[
            "ka", "lo", "mi", "ra", "te", "su", "ber", "an", "do", "ri", "ya", "zu", "ne", "ko",
            "li", "ma", "şe", "ğu", "çı", "ö", "ü", "ı", "tan", "bul", "ro", "ve", "he", "art",
            "son", "gel",
        ];
        const CODECS: &[(&str, i64)] = &[("FLAC", 900), ("MP3", 320), ("AAC", 256), ("Opus", 160)];

        let mut rng = Rng(0x0123_4567_89AB_CDEF);
        let mut vocab: Vec<String> = REAL_WORDS.iter().map(|w| (*w).to_owned()).collect();
        while vocab.len() < 4000 {
            let syllables = 1 + rng.below(3);
            vocab.push((0..syllables).map(|_| *rng.pick(SYLLABLES)).collect());
        }
        let phrase = |rng: &mut Rng, words: usize| -> String {
            (0..words)
                .map(|_| title_case(rng.pick(&vocab)))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let artists: Vec<String> = (0..5000).map(|_| phrase(&mut rng, 2)).collect();
        let albums: Vec<String> = (0..15_000)
            .map(|_| {
                let words = 1 + rng.below(3);
                phrase(&mut rng, words)
            })
            .collect();

        let conn = open_db();
        let started = Instant::now();
        conn.execute_batch("BEGIN").expect("begin");
        {
            let mut insert_track = conn
                .prepare(
                    "INSERT INTO tracks(id, path, subsong, added, codec, bitrate, samplerate,
                                        title, artist, album_artist, album, date, year, genre,
                                        track_no, disc_no, in_library)
                     VALUES (?1, ?2, 0, ?3, ?4, ?5, 44100, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 1, 1)",
                )
                .expect("prepare track insert");
            let mut insert_fts = conn
                .prepare(
                    "INSERT INTO tracks_fts(rowid, title, artist, album_artist, album, genre)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .expect("prepare fts insert");
            let mut insert_value = conn
                .prepare(
                    "INSERT INTO track_values(track_id, field, value) VALUES (?1, 'artist', ?2)",
                )
                .expect("prepare value insert");
            let mut insert_stats = conn
                .prepare(
                    "INSERT INTO stats(key, play_count, last_played, rating) VALUES (?1, ?2, ?3, ?4)",
                )
                .expect("prepare stats insert");
            for id in 1..=TRACKS {
                let album_no = ((id - 1) / 10) as usize;
                let artist_no = album_no / 3;
                let main_artist = &artists[artist_no % artists.len()];
                let album = &albums[album_no % albums.len()];
                let featured = (rng.below(10) == 0).then(|| rng.pick(&artists).clone());
                let artist = match &featured {
                    Some(other) => format!("{main_artist}; {other}"),
                    None => main_artist.clone(),
                };
                let words = 1 + rng.below(4);
                let title = phrase(&mut rng, words);
                let genre = GENRES[artist_no % GENRES.len()];
                let year = 1950 + (album_no as i64 * 7) % 76;
                let track_no = (id - 1) % 10 + 1;
                let (codec, bitrate) = *rng.pick(CODECS);
                let path = format!(
                    r"C:\Music\{main_artist}\{album} [{album_no}]\{track_no:02} {title}.{}",
                    codec.to_lowercase()
                );
                let added = NOW - rng.below(3650) as i64 * DAY - rng.below(86_400) as i64;
                insert_track
                    .execute(params![
                        id,
                        path,
                        added,
                        codec,
                        bitrate,
                        title,
                        artist,
                        main_artist,
                        album,
                        year.to_string(),
                        year,
                        genre,
                        track_no
                    ])
                    .expect("insert track");
                insert_fts
                    .execute(params![
                        id,
                        fold(&title),
                        fold(&artist),
                        fold(main_artist),
                        fold(album),
                        fold(genre)
                    ])
                    .expect("insert fts");
                if let Some(other) = featured {
                    insert_value
                        .execute(params![id, main_artist])
                        .expect("value");
                    insert_value.execute(params![id, other]).expect("value");
                }
                if rng.below(10) < 3 {
                    let plays = 1 + rng.below(100) as i64;
                    let last_played = NOW - rng.below(365 * 86_400) as i64;
                    let rating = rng.below(6) as i64;
                    insert_stats
                        .execute(params![format!("{path}#0"), plays, last_played, rating])
                        .expect("insert stats");
                }
            }
        }
        conn.execute_batch("COMMIT").expect("commit");
        println!(
            "built {TRACKS} tracks in {:.1} s",
            started.elapsed().as_secs_f64()
        );

        let artist42 = artists.get(42).cloned().unwrap_or_default();
        let mut queries: Vec<String> = [
            "love",
            "a",
            "lo",
            "love heart",
            "istanbul",
            "ışık",
            "zzzz",
            "\"blue night\"",
            "artist HAS ber",
            "title HAS ı",
            "genre IS rock",
            "year GREATER 2000 AND genre IS rock",
            "NOT genre IS rock",
            "year IS 1999",
            "rating GREATER 3",
            "playcount GREATER 50",
            "\"last played\" DURING LAST 7 DAYS",
            "added DURING LAST 30 DAYS",
            "(love OR heart) year LESS 1990",
            "love OR genre IS jazz",
            "filename HAS 01",
            "comment MISSING",
        ]
        .iter()
        .map(|q| (*q).to_owned())
        .collect();
        queries.push(format!("artist IS \"{artist42}\""));
        queries.push(format!("\"album artist\" IS \"{artist42}\""));

        // Per keystroke: compile + prepare + run + collect the ids.
        let measure = |query: &str| {
            let mut times = Vec::new();
            let mut rows = 0;
            for _ in 0..7 {
                let start = Instant::now();
                let c = compile(query, NOW).expect("benchmark query compiles");
                rows = try_run(&conn, &c.where_sql, &c.params, "")
                    .expect("benchmark query runs")
                    .len();
                times.push(start.elapsed());
            }
            times.sort();
            println!(
                "{query:<48} {rows:>7}   {:>6.1} ms   {:>6.1} ms",
                ms(times[0]),
                ms(times[3])
            );
        };
        let show_plan = |query: &str| {
            let c = compile(query, NOW).expect("compiles");
            let plan_sql = format!("EXPLAIN QUERY PLAN {}", select_sql(&c.where_sql, ""));
            let mut stmt = conn.prepare(&plan_sql).expect("plan");
            let plan = stmt
                .query_map(params_from_iter(c.params.iter().map(to_value)), |row| {
                    row.get::<_, String>(3)
                })
                .expect("plan rows")
                .collect::<rusqlite::Result<Vec<_>>>()
                .expect("plan rows");
            println!("plan for {query:?}: {}", plan.join(" | "));
        };

        println!(
            "{:<48} {:>7}   {:>9}   {:>9}",
            "query", "rows", "min", "median"
        );
        for query in &queries {
            measure(query.as_str());
        }
        for query in [
            "love",
            "year GREATER 2000 AND genre IS rock",
            "rating GREATER 3",
        ] {
            show_plan(query);
        }

        // A database-layer option outside this module: indexing the stats key
        // expression lets SQLite start selective stats predicates from `stats`.
        conn.execute_batch(
            "CREATE INDEX tracks_stats_key ON tracks(path || '#' || subsong); ANALYZE;",
        )
        .expect("stats key index");
        println!("-- with an index on tracks(path || '#' || subsong), after ANALYZE:");
        for query in [
            "rating GREATER 3",
            "rating IS 5",
            "playcount GREATER 50",
            "\"last played\" DURING LAST 7 DAYS",
            "love",
            "genre IS rock",
        ] {
            measure(query);
        }
        show_plan("\"last played\" DURING LAST 7 DAYS");

        let complex = "(love OR heart) year LESS 1990 NOT genre IS rock \
                       \"album artist\" IS x rating GREATER 3";
        let start = Instant::now();
        for _ in 0..10_000 {
            std::hint::black_box(compile(std::hint::black_box(complex), NOW).ok());
        }
        println!(
            "compile() of a 6-term query: {:.1} µs",
            start.elapsed().as_secs_f64() * 1e6 / 10_000.0
        );
    }
}

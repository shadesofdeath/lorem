//! A small backtracking regular-expression engine (find/replace in the tag editor).
//!
//! # Syntax
//!
//! - Literals, and the escapes `\\ \. \* \+ \? \( \) \[ \] \{ \} \| \^ \$ \/ \- \t \n
//!   \r`; any other escaped ASCII punctuation is a literal too.
//! - Classes: `\d \D` (ASCII digits), `\w \W` (Unicode alphanumeric or `_`), `\s \S`
//!   (Unicode white space), `.` (any character except `\n`) and brackets `[abc]
//!   [^abc] [a-z] [\d_-]` (a `]` right after `[` or `[^` and a `-` at either end are
//!   literal).
//! - Assertions: `^` and `$` (start and end of the whole text), `\b \B` (word
//!   boundary, words made of `\w` characters).
//! - Groups `( )`, numbered from 1 in the order of their `(`, and non-capturing
//!   `(?: )`; alternation `|`; quantifiers `* + ? {n} {n,} {n,m}` (bounds up to
//!   [`MAX_REPEAT`]), lazy with a trailing `?` (`*? +? ?? {n,m}?`).
//! - `(?i)` at the very start of the pattern turns on case-insensitive matching.
//! - Everything else a [`RegexError`] names: backreferences, lookaround, named and
//!   atomic groups, possessive quantifiers, other flags, `\p{…}`, `\x…`, `\A`, `\z`.
//!
//! # Matching
//!
//! Leftmost-first (Perl) semantics over `char`s: the earliest start wins, and there
//! the first alternative / greedy or lazy choice that leads to a match. Positions are
//! byte offsets into the text and always fall on UTF-8 boundaries. A group repeated by
//! a quantifier keeps the span of its last iteration that took part.
//!
//! # Case-insensitivity
//!
//! Simple case folding through `char::to_lowercase`: two characters are equal when
//! their lowercase mappings are, a character whose lowercase is several characters
//! counting as its own lowercase. Turkish dotted and dotless i are not paired: `I`
//! folds to `i`, while `İ` (lowercase `i̇`, two characters) and `ı` (already lowercase,
//! uppercase `I`) only fold to themselves. So `(?i)i` matches `i` and `I` but neither
//! `İ` nor `ı`, and `(?i)ı` matches only `ı`; write `[iIİı]` for every Turkish i. A few
//! other characters that full Unicode case folding joins stay apart for the same
//! reason (`ς`/`σ`, `ſ`/`s`).
//!
//! # Robustness
//!
//! A pattern compiles to a small instruction program that a backtracking matcher runs
//! with an explicit stack (no recursion, so long texts cannot overflow the call stack).
//! The matcher remembers every (branch instruction, position) state it has entered
//! during a search and never enters one twice: a state that failed once fails again, so
//! a search takes at most about (branches × text length) steps, `(a*)*b` stays fast and
//! loops over empty matches end. A step budget per search ([`DEFAULT_STEP_LIMIT`],
//! [`Regex::with_step_limit`]) bounds the rest: a search that runs out of steps counts
//! as "no match", and the `try_` methods report it as [`MatchError::BudgetExceeded`].

use std::collections::HashSet;
use std::fmt;
use std::ops::Range;

/// Largest bound of a counted repetition (`{n}`, `{n,}`, `{n,m}`).
pub const MAX_REPEAT: u32 = 1000;

/// Steps (executed instructions) one search may take unless
/// [`Regex::with_step_limit`] says otherwise.
pub const DEFAULT_STEP_LIMIT: u64 = 1_000_000;

/// Largest compiled program, in instructions.
const MAX_PROGRAM: usize = 50_000;

/// Deepest group nesting (the parser recurses once per level).
const MAX_DEPTH: usize = 100;

/// Largest table of entered states kept as a bitmap (4 MiB); bigger searches use a set.
const MAX_DENSE_BITS: u64 = 1 << 25;

/// An unset capture slot.
const NONE: usize = usize::MAX;

/// What is wrong with a pattern, for localized messages ([`RegexError::message`] has
/// the English text).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RegexErrorKind {
    /// A `(` without its `)`.
    UnclosedGroup,
    /// A `)` without its `(`.
    UnmatchedParen,
    /// A `[` without its `]`.
    UnclosedClass,
    /// A quantifier after nothing, after an assertion or after another quantifier.
    NothingToRepeat,
    /// A malformed `{…}` repetition, or `{n,m}` with n above m.
    InvalidRepeat,
    /// A repetition bound above [`MAX_REPEAT`].
    RepeatTooLarge,
    /// A class range that ends before it starts (`[z-a]`).
    InvalidRange,
    /// An unknown escape (`\q`, `\p{L}`), or a `\` at the end of the pattern.
    InvalidEscape,
    /// A backreference (`\1`, `\k<name>`).
    Backreference,
    /// Lookahead or lookbehind (`(?=`, `(?!`, `(?<=`, `(?<!`).
    Lookaround,
    /// A named group (`(?<name>`, `(?P<name>`, `(?'name'`).
    NamedGroup,
    /// Another `(?…)` construct: atomic groups, comments, flags other than a leading
    /// `(?i)`.
    UnsupportedGroup,
    /// A possessive quantifier (`a*+`).
    Possessive,
    /// Groups nested too deeply.
    TooDeep,
    /// Repetitions that expand to too large a program.
    TooLarge,
}

/// A pattern that cannot be compiled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegexError {
    /// What is wrong.
    pub kind: RegexErrorKind,
    /// What is wrong, in English.
    pub message: String,
    /// Byte offset in the pattern where the problem starts (0 for [`TooLarge`]).
    ///
    /// [`TooLarge`]: RegexErrorKind::TooLarge
    pub position: usize,
}

impl fmt::Display for RegexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (at position {})", self.message, self.position)
    }
}

impl std::error::Error for RegexError {}

fn error(kind: RegexErrorKind, message: impl Into<String>, position: usize) -> RegexError {
    RegexError {
        kind,
        message: message.into(),
        position,
    }
}

/// Why a search gave up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MatchError {
    /// The search took more steps than the regex's step limit.
    BudgetExceeded,
}

impl fmt::Display for MatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the search took too many steps")
    }
}

impl std::error::Error for MatchError {}

/// A zero-width test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Assertion {
    Start,
    End,
    WordBoundary,
    NotWordBoundary,
}

/// `\d`, `\w`, `\s`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Perl {
    Digit,
    Word,
    Space,
}

impl Perl {
    fn matches(self, c: char) -> bool {
        match self {
            Perl::Digit => c.is_ascii_digit(),
            Perl::Word => is_word(c),
            Perl::Space => c.is_whitespace(),
        }
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// A character class: `[…]`, or `\d \w \s` and their negations.
#[derive(Clone, Debug, Default)]
struct Class {
    negated: bool,
    /// Sorted, non-overlapping inclusive ranges.
    ranges: Vec<(char, char)>,
    /// Perl classes inside, each with its own negation (`\D` is `(Digit, true)`).
    perl: Vec<(Perl, bool)>,
}

impl Class {
    fn perl(class: Perl, negated: bool) -> Class {
        Class {
            perl: vec![(class, negated)],
            ..Class::default()
        }
    }

    fn contains(&self, c: char) -> bool {
        self.ranges.iter().any(|&(lo, hi)| lo <= c && c <= hi)
            || self.perl.iter().any(|&(p, neg)| p.matches(c) != neg)
    }

    /// Whether `c` belongs to the class; with `fold`, its single-character lowercase
    /// and uppercase forms count too.
    fn matches(&self, c: char, fold: bool) -> bool {
        let mut hit = self.contains(c);
        if !hit && fold {
            let (lower, upper) = (lower1(c), upper1(c));
            hit = (lower != c && self.contains(lower)) || (upper != c && self.contains(upper));
        }
        hit != self.negated
    }

    /// Sorts and merges the ranges; with `fold`, first adds the lowercase forms of the
    /// characters of small ranges (so `(?i)[ẞ]` also takes `ß`, which has no
    /// single-character uppercase).
    fn finish(&mut self, fold: bool) {
        if fold {
            let mut extra = Vec::new();
            for &(lo, hi) in &self.ranges {
                if u32::from(hi) - u32::from(lo) >= 256 {
                    continue;
                }
                for c in lo..=hi {
                    let l = lower1(c);
                    if l < lo || l > hi {
                        extra.push((l, l));
                    }
                }
            }
            self.ranges.extend(extra);
        }
        self.ranges.sort_unstable();
        let mut merged: Vec<(char, char)> = Vec::with_capacity(self.ranges.len());
        for &(lo, hi) in &self.ranges {
            match merged.last_mut() {
                Some(last) if u32::from(lo) <= u32::from(last.1).saturating_add(1) => {
                    last.1 = last.1.max(hi);
                }
                _ => merged.push((lo, hi)),
            }
        }
        self.ranges = merged;
    }
}

/// The single-character lowercase mapping of `c`, or `c` when there is none.
fn lower1(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    let mut it = c.to_lowercase();
    match (it.next(), it.next()) {
        (Some(l), None) => l,
        _ => c,
    }
}

/// The single-character uppercase mapping of `c`, or `c` when there is none.
fn upper1(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_uppercase();
    }
    let mut it = c.to_uppercase();
    match (it.next(), it.next()) {
        (Some(u), None) => u,
        _ => c,
    }
}

/// Parsed pattern.
#[derive(Clone, Debug)]
enum Node {
    Empty,
    Char(char),
    /// `.`
    Any,
    /// Index into the class table.
    Class(usize),
    Assert(Assertion),
    /// A group with its capture index (none for `(?:…)`).
    Group(Box<Node>, Option<usize>),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat {
        node: Box<Node>,
        min: u32,
        max: Option<u32>,
        greedy: bool,
    },
}

/// What a `\x` inside brackets stands for.
enum ClassAtom {
    Char(char),
    Perl(Perl, bool),
}

/// Recursive-descent parser over the pattern.
struct Parser<'p> {
    pattern: &'p str,
    /// Byte offset of the next character.
    pos: usize,
    /// Capture groups opened so far.
    groups: usize,
    depth: usize,
    fold: bool,
    classes: Vec<Class>,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.pattern.get(self.pos..)?.chars().next()
    }

    fn peek2(&self) -> Option<char> {
        let mut it = self.pattern.get(self.pos..)?.chars();
        it.next();
        it.next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += c.len_utf8();
            true
        } else {
            false
        }
    }

    fn alternation(&mut self) -> Result<Node, RegexError> {
        let mut alts = vec![self.concat()?];
        while self.eat('|') {
            alts.push(self.concat()?);
        }
        Ok(if alts.len() == 1 {
            alts.pop().unwrap_or(Node::Empty)
        } else {
            Node::Alt(alts)
        })
    }

    fn concat(&mut self) -> Result<Node, RegexError> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.atom()?;
            items.push(self.quantified(atom)?);
        }
        Ok(match items.len() {
            0 => Node::Empty,
            1 => items.pop().unwrap_or(Node::Empty),
            _ => Node::Concat(items),
        })
    }

    fn atom(&mut self) -> Result<Node, RegexError> {
        let start = self.pos;
        let Some(c) = self.bump() else {
            return Ok(Node::Empty);
        };
        Ok(match c {
            '(' => self.group(start)?,
            '[' => {
                let class = self.class(start)?;
                self.classes.push(class);
                Node::Class(self.classes.len() - 1)
            }
            '.' => Node::Any,
            '^' => Node::Assert(Assertion::Start),
            '$' => Node::Assert(Assertion::End),
            '\\' => self.escape(start)?,
            '*' | '+' | '?' | '{' => {
                return Err(error(
                    RegexErrorKind::NothingToRepeat,
                    format!("nothing to repeat before '{c}'"),
                    start,
                ))
            }
            c => Node::Char(c),
        })
    }

    /// The quantifier after `atom`, if any.
    fn quantified(&mut self, atom: Node) -> Result<Node, RegexError> {
        let start = self.pos;
        let (min, max) = match self.peek() {
            Some('{') => self.braces()?,
            Some(c @ ('*' | '+' | '?')) => {
                self.bump();
                match c {
                    '*' => (0, None),
                    '+' => (1, None),
                    _ => (0, Some(1)),
                }
            }
            _ => return Ok(atom),
        };
        if matches!(atom, Node::Assert(_)) {
            return Err(error(
                RegexErrorKind::NothingToRepeat,
                "an assertion cannot be repeated",
                start,
            ));
        }
        let greedy = !self.eat('?');
        match self.peek() {
            Some('+') => Err(error(
                RegexErrorKind::Possessive,
                "possessive quantifiers are not supported",
                self.pos,
            )),
            Some('*' | '?' | '{') => Err(error(
                RegexErrorKind::NothingToRepeat,
                "a quantifier cannot follow another quantifier; use a group",
                self.pos,
            )),
            _ => Ok(Node::Repeat {
                node: Box::new(atom),
                min,
                max,
                greedy,
            }),
        }
    }

    /// `{n}`, `{n,}` or `{n,m}`, consumed.
    fn braces(&mut self) -> Result<(u32, Option<u32>), RegexError> {
        let start = self.pos;
        self.bump();
        let invalid = || {
            error(
                RegexErrorKind::InvalidRepeat,
                "invalid repetition: expected {n}, {n,} or {n,m}",
                start,
            )
        };
        let min = self.count(start)?.ok_or_else(invalid)?;
        let max = if self.eat(',') {
            self.count(start)?
        } else {
            Some(min)
        };
        if !self.eat('}') {
            return Err(invalid());
        }
        if max.is_some_and(|max| min > max) {
            return Err(error(
                RegexErrorKind::InvalidRepeat,
                "invalid repetition: the minimum is above the maximum",
                start,
            ));
        }
        Ok((min, max))
    }

    /// A decimal number (`None` without digits); values above [`MAX_REPEAT`] fail.
    fn count(&mut self, start: usize) -> Result<Option<u32>, RegexError> {
        let mut value: Option<u32> = None;
        while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
            self.bump();
            let v = value.unwrap_or(0).saturating_mul(10).saturating_add(d);
            value = Some(v.min(MAX_REPEAT + 1));
        }
        match value {
            Some(v) if v > MAX_REPEAT => Err(error(
                RegexErrorKind::RepeatTooLarge,
                format!("repetition count above {MAX_REPEAT}"),
                start,
            )),
            v => Ok(v),
        }
    }

    /// The group whose `(` is at `start` (already consumed).
    fn group(&mut self, start: usize) -> Result<Node, RegexError> {
        let mut capture = None;
        if self.eat('?') {
            match self.peek() {
                Some(':') => {
                    self.bump();
                }
                Some('=' | '!') => return Err(lookaround(start)),
                Some('<') if matches!(self.peek2(), Some('=' | '!')) => {
                    return Err(lookaround(start))
                }
                Some('P') if self.peek2() == Some('=') => {
                    return Err(error(
                        RegexErrorKind::Backreference,
                        "backreferences are not supported",
                        start,
                    ))
                }
                Some('<' | 'P' | '\'') => {
                    return Err(error(
                        RegexErrorKind::NamedGroup,
                        "named groups are not supported; use ( ) and $1",
                        start,
                    ))
                }
                Some('>') => {
                    return Err(error(
                        RegexErrorKind::UnsupportedGroup,
                        "atomic groups are not supported",
                        start,
                    ))
                }
                Some(c) if c.is_ascii_alphabetic() || c == '-' => {
                    return Err(error(
                        RegexErrorKind::UnsupportedGroup,
                        "only a (?i) flag at the start of the pattern is supported",
                        start,
                    ))
                }
                _ => {
                    return Err(error(
                        RegexErrorKind::UnsupportedGroup,
                        "unknown group syntax (?…)",
                        start,
                    ))
                }
            }
        } else {
            self.groups += 1;
            capture = Some(self.groups);
        }
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(error(
                RegexErrorKind::TooDeep,
                "groups nested too deeply",
                start,
            ));
        }
        let inner = self.alternation()?;
        if !self.eat(')') {
            return Err(error(
                RegexErrorKind::UnclosedGroup,
                "unclosed group: missing ')'",
                start,
            ));
        }
        self.depth -= 1;
        Ok(Node::Group(Box::new(inner), capture))
    }

    /// The escape whose `\` is at `start` (already consumed), outside brackets.
    fn escape(&mut self, start: usize) -> Result<Node, RegexError> {
        let Some(c) = self.bump() else {
            return Err(trailing_backslash(start));
        };
        if let Some((class, negated)) = perl_class(c) {
            self.classes.push(Class::perl(class, negated));
            return Ok(Node::Class(self.classes.len() - 1));
        }
        Ok(match c {
            'b' => Node::Assert(Assertion::WordBoundary),
            'B' => Node::Assert(Assertion::NotWordBoundary),
            c => Node::Char(self.literal_escape(c, start)?),
        })
    }

    /// The character an escape `\c` stands for (`\t \n \r` and punctuation).
    fn literal_escape(&self, c: char, start: usize) -> Result<char, RegexError> {
        let message = match c {
            't' => return Ok('\t'),
            'n' => return Ok('\n'),
            'r' => return Ok('\r'),
            '1'..='9' => {
                return Err(error(
                    RegexErrorKind::Backreference,
                    "backreferences are not supported",
                    start,
                ))
            }
            'k' if self.peek() == Some('<') => {
                return Err(error(
                    RegexErrorKind::Backreference,
                    "backreferences are not supported",
                    start,
                ))
            }
            'p' | 'P' => "Unicode property classes (\\p, \\P) are not supported".to_string(),
            'x' | 'u' => "hexadecimal and Unicode escapes are not supported".to_string(),
            'A' | 'z' | 'Z' => "\\A, \\z and \\Z are not supported; use ^ and $".to_string(),
            c if c.is_alphanumeric() => format!("unknown escape \\{c}"),
            c => return Ok(c),
        };
        Err(error(RegexErrorKind::InvalidEscape, message, start))
    }

    /// The bracket class whose `[` is at `start` (already consumed).
    fn class(&mut self, start: usize) -> Result<Class, RegexError> {
        let unclosed = || {
            error(
                RegexErrorKind::UnclosedClass,
                "unclosed character class: missing ']'",
                start,
            )
        };
        let mut class = Class {
            negated: self.eat('^'),
            ..Class::default()
        };
        let mut first = true;
        loop {
            let item = self.pos;
            let c = self.bump().ok_or_else(unclosed)?;
            if c == ']' && !first {
                break;
            }
            first = false;
            let lo = match self.class_atom(c, item)? {
                ClassAtom::Perl(p, negated) => {
                    class.perl.push((p, negated));
                    continue;
                }
                ClassAtom::Char(lo) => lo,
            };
            if self.peek() != Some('-') || matches!(self.peek2(), Some(']') | None) {
                class.ranges.push((lo, lo));
                continue;
            }
            self.bump();
            let hi_at = self.pos;
            let h = self.bump().ok_or_else(unclosed)?;
            match self.class_atom(h, hi_at)? {
                ClassAtom::Char(hi) if hi < lo => {
                    return Err(error(
                        RegexErrorKind::InvalidRange,
                        "invalid class range: the end comes before the start",
                        item,
                    ))
                }
                ClassAtom::Char(hi) => class.ranges.push((lo, hi)),
                // `[a-\d]`: the dash is a literal.
                ClassAtom::Perl(p, negated) => {
                    class.ranges.push((lo, lo));
                    class.ranges.push(('-', '-'));
                    class.perl.push((p, negated));
                }
            }
        }
        class.finish(self.fold);
        Ok(class)
    }

    /// One member of a bracket class starting with `c` (at `start`).
    fn class_atom(&mut self, c: char, start: usize) -> Result<ClassAtom, RegexError> {
        if c != '\\' {
            return Ok(ClassAtom::Char(c));
        }
        let Some(e) = self.bump() else {
            return Err(trailing_backslash(start));
        };
        if let Some((class, negated)) = perl_class(e) {
            return Ok(ClassAtom::Perl(class, negated));
        }
        Ok(match e {
            'b' => {
                return Err(error(
                    RegexErrorKind::InvalidEscape,
                    "\\b is not allowed inside a class",
                    start,
                ))
            }
            e => ClassAtom::Char(self.literal_escape(e, start)?),
        })
    }
}

/// The Perl class an escape letter names (`d D w W s S`) and whether it is negated.
fn perl_class(c: char) -> Option<(Perl, bool)> {
    Some(match c {
        'd' => (Perl::Digit, false),
        'D' => (Perl::Digit, true),
        'w' => (Perl::Word, false),
        'W' => (Perl::Word, true),
        's' => (Perl::Space, false),
        'S' => (Perl::Space, true),
        _ => return None,
    })
}

fn lookaround(start: usize) -> RegexError {
    error(
        RegexErrorKind::Lookaround,
        "lookahead and lookbehind are not supported",
        start,
    )
}

fn trailing_backslash(start: usize) -> RegexError {
    error(
        RegexErrorKind::InvalidEscape,
        "the pattern ends with a backslash",
        start,
    )
}

/// One instruction of a compiled program.
#[derive(Clone, Copy, Debug)]
enum Inst {
    Char(char),
    /// A character whose single-character lowercase mapping is this one.
    Fold(char),
    /// Any character except `\n`.
    Any,
    Class(u32),
    Assert(Assertion),
    /// Continue at `first`; on failure retry at `second` from the same position.
    /// `memo` numbers the split in the table of entered states.
    Split {
        first: u32,
        second: u32,
        memo: u32,
    },
    Jump(u32),
    /// Stores the position in a capture slot (group `n` uses slots 2n and 2n+1).
    Save(u32),
    Match,
}

/// Turns the syntax tree into a program.
struct Compiler {
    prog: Vec<Inst>,
    splits: u32,
    fold: bool,
}

impl Compiler {
    fn here(&self) -> u32 {
        // Bounded by MAX_PROGRAM.
        self.prog.len() as u32
    }

    fn emit(&mut self, inst: Inst) -> Result<u32, RegexError> {
        if self.prog.len() >= MAX_PROGRAM {
            return Err(error(
                RegexErrorKind::TooLarge,
                "pattern too large: its repetitions expand to too many instructions",
                0,
            ));
        }
        let at = self.here();
        self.prog.push(inst);
        Ok(at)
    }

    /// A split whose targets [`Compiler::patch`] fills in later.
    fn split(&mut self) -> Result<u32, RegexError> {
        let memo = self.splits;
        self.splits += 1;
        self.emit(Inst::Split {
            first: 0,
            second: 0,
            memo,
        })
    }

    fn patch(&mut self, at: u32, first: u32, second: u32) {
        if let Some(Inst::Split {
            first: f,
            second: s,
            ..
        }) = self.prog.get_mut(at as usize)
        {
            *f = first;
            *s = second;
        }
    }

    fn compile(&mut self, node: &Node) -> Result<(), RegexError> {
        match node {
            Node::Empty => {}
            Node::Char(c) if self.fold => {
                self.emit(Inst::Fold(lower1(*c)))?;
            }
            Node::Char(c) => {
                self.emit(Inst::Char(*c))?;
            }
            Node::Any => {
                self.emit(Inst::Any)?;
            }
            // Bounded by MAX_PROGRAM: each class is one instruction of the tree.
            Node::Class(i) => {
                self.emit(Inst::Class(*i as u32))?;
            }
            Node::Assert(a) => {
                self.emit(Inst::Assert(*a))?;
            }
            Node::Group(inner, capture) => {
                // Group numbers are bounded by the pattern length.
                let slot = capture.map(|i| 2 * i as u32);
                if let Some(slot) = slot {
                    self.emit(Inst::Save(slot))?;
                }
                self.compile(inner)?;
                if let Some(slot) = slot {
                    self.emit(Inst::Save(slot + 1))?;
                }
            }
            Node::Concat(items) => {
                for item in items {
                    self.compile(item)?;
                }
            }
            Node::Alt(alts) => {
                let mut jumps = Vec::new();
                let last = alts.len().saturating_sub(1);
                for (i, alt) in alts.iter().enumerate() {
                    if i == last {
                        self.compile(alt)?;
                        break;
                    }
                    let split = self.split()?;
                    self.compile(alt)?;
                    jumps.push(self.emit(Inst::Jump(0))?);
                    let next = self.here();
                    self.patch(split, split + 1, next);
                }
                let end = self.here();
                for j in jumps {
                    if let Some(Inst::Jump(target)) = self.prog.get_mut(j as usize) {
                        *target = end;
                    }
                }
            }
            Node::Repeat {
                node,
                min,
                max,
                greedy,
            } => self.repeat(node, *min, *max, *greedy)?,
        }
        Ok(())
    }

    fn repeat(
        &mut self,
        node: &Node,
        min: u32,
        max: Option<u32>,
        greedy: bool,
    ) -> Result<(), RegexError> {
        // Repeating nothing is nothing (and must not cost time either).
        if max == Some(0) || emits_nothing(node) {
            return Ok(());
        }
        let order = |body: u32, exit: u32| if greedy { (body, exit) } else { (exit, body) };
        match max {
            // x{n,}: n-1 copies, then x followed by a split back to it.
            None if min > 0 => {
                for _ in 1..min {
                    self.compile(node)?;
                }
                let body = self.here();
                self.compile(node)?;
                let split = self.split()?;
                let (first, second) = order(body, split + 1);
                self.patch(split, first, second);
            }
            None => {
                let split = self.split()?;
                self.compile(node)?;
                self.emit(Inst::Jump(split))?;
                let exit = self.here();
                let (first, second) = order(split + 1, exit);
                self.patch(split, first, second);
            }
            // x{n,m}: n copies, then m-n optional ones that all skip to the end.
            Some(max) => {
                for _ in 0..min {
                    self.compile(node)?;
                }
                let mut splits = Vec::new();
                for _ in min..max {
                    splits.push(self.split()?);
                    self.compile(node)?;
                }
                let exit = self.here();
                for split in splits {
                    let (first, second) = order(split + 1, exit);
                    self.patch(split, first, second);
                }
            }
        }
        Ok(())
    }
}

/// Whether `node` compiles to no instruction at all.
fn emits_nothing(node: &Node) -> bool {
    match node {
        Node::Empty => true,
        Node::Group(inner, None) => emits_nothing(inner),
        Node::Concat(items) => items.iter().all(emits_nothing),
        Node::Repeat { node, max, .. } => *max == Some(0) || emits_nothing(node),
        _ => false,
    }
}

/// Whether every match must start at position 0.
fn anchored(node: &Node) -> bool {
    match node {
        Node::Assert(Assertion::Start) => true,
        Node::Group(inner, _) => anchored(inner),
        Node::Concat(items) => items.first().is_some_and(anchored),
        Node::Alt(alts) => alts.iter().all(anchored),
        _ => false,
    }
}

/// The character every match starts with, when the pattern fixes one.
fn first_char(node: &Node) -> Option<char> {
    match node {
        Node::Char(c) => Some(*c),
        Node::Group(inner, _) => first_char(inner),
        Node::Concat(items) => items.first().and_then(first_char),
        Node::Repeat { node, min, .. } if *min > 0 => first_char(node),
        _ => None,
    }
}

/// A compiled regular expression. Immutable and shareable between threads; every
/// search allocates its own small matching state.
#[derive(Clone, Debug)]
pub struct Regex {
    pattern: String,
    prog: Vec<Inst>,
    classes: Vec<Class>,
    /// Capture groups, group 0 included.
    groups: usize,
    splits: usize,
    fold: bool,
    anchored: bool,
    first: Option<char>,
    step_limit: u64,
}

impl Regex {
    /// Compiles `pattern` (case-sensitive unless it starts with `(?i)`).
    pub fn new(pattern: &str) -> Result<Regex, RegexError> {
        Regex::with_options(pattern, false)
    }

    /// Compiles `pattern`; `case_insensitive` has the effect of a leading `(?i)`.
    pub fn with_options(pattern: &str, case_insensitive: bool) -> Result<Regex, RegexError> {
        let leading_flag = pattern.starts_with("(?i)");
        let fold = case_insensitive || leading_flag;
        let mut parser = Parser {
            pattern,
            pos: if leading_flag { 4 } else { 0 },
            groups: 0,
            depth: 0,
            fold,
            classes: Vec::new(),
        };
        let tree = parser.alternation()?;
        if parser.pos < pattern.len() {
            // Only a `)` stops the top-level alternation early.
            return Err(error(
                RegexErrorKind::UnmatchedParen,
                "unmatched ')'",
                parser.pos,
            ));
        }
        let mut compiler = Compiler {
            prog: Vec::new(),
            splits: 0,
            fold,
        };
        compiler.emit(Inst::Save(0))?;
        compiler.compile(&tree)?;
        compiler.emit(Inst::Save(1))?;
        compiler.emit(Inst::Match)?;
        Ok(Regex {
            pattern: pattern.to_string(),
            prog: compiler.prog,
            classes: parser.classes,
            groups: parser.groups + 1,
            splits: compiler.splits as usize,
            fold,
            anchored: anchored(&tree),
            first: if fold { None } else { first_char(&tree) },
            step_limit: DEFAULT_STEP_LIMIT,
        })
    }

    /// The same regex with another step budget per search (at least 1).
    pub fn with_step_limit(mut self, steps: u64) -> Regex {
        self.step_limit = steps.max(1);
        self
    }

    /// The pattern as given.
    pub fn as_str(&self) -> &str {
        &self.pattern
    }

    /// Number of capture groups, group 0 (the whole match) included.
    pub fn captures_len(&self) -> usize {
        self.groups
    }

    /// Whether matching ignores case (option or leading `(?i)`).
    pub fn is_case_insensitive(&self) -> bool {
        self.fold
    }

    /// Steps one search may take.
    pub fn step_limit(&self) -> u64 {
        self.step_limit
    }

    /// Whether the pattern matches somewhere in `text`.
    pub fn is_match(&self, text: &str) -> bool {
        self.try_is_match(text).unwrap_or(false)
    }

    /// [`Regex::is_match`] that reports an exhausted step budget.
    pub fn try_is_match(&self, text: &str) -> Result<bool, MatchError> {
        Ok(self.try_find(text)?.is_some())
    }

    /// Byte range of the leftmost match.
    pub fn find(&self, text: &str) -> Option<Range<usize>> {
        self.try_find(text).unwrap_or(None)
    }

    /// [`Regex::find`] that reports an exhausted step budget.
    pub fn try_find(&self, text: &str) -> Result<Option<Range<usize>>, MatchError> {
        let mut m = Matcher::new(self, text);
        Ok(if m.search(0)? { m.group(0) } else { None })
    }

    /// The successive non-overlapping matches. After an empty match the next search
    /// starts one character later, so empty matches never repeat and a non-empty match
    /// may directly follow one.
    pub fn find_iter<'r, 't>(&'r self, text: &'t str) -> FindIter<'r, 't> {
        FindIter {
            matcher: Matcher::new(self, text),
            next: Some(0),
            exhausted: false,
        }
    }

    /// The groups of the leftmost match.
    pub fn captures(&self, text: &str) -> Option<Captures> {
        self.try_captures(text).unwrap_or(None)
    }

    /// [`Regex::captures`] that reports an exhausted step budget.
    pub fn try_captures(&self, text: &str) -> Result<Option<Captures>, MatchError> {
        let mut m = Matcher::new(self, text);
        Ok(if m.search(0)? {
            Some(m.captures())
        } else {
            None
        })
    }

    /// `text` with the leftmost match replaced (see [`Captures::expand`] for the
    /// replacement syntax).
    pub fn replace_first(&self, text: &str, replacement: &str) -> String {
        self.replace(text, replacement, 1).0
    }

    /// [`Regex::replace_first`] that reports an exhausted step budget.
    pub fn try_replace_first(&self, text: &str, replacement: &str) -> Result<String, MatchError> {
        match self.replace(text, replacement, 1) {
            (_, true) => Err(MatchError::BudgetExceeded),
            (out, false) => Ok(out),
        }
    }

    /// `text` with every match of [`Regex::find_iter`] replaced. A search that runs out
    /// of steps ends the replacing: the rest of the text stays as it is.
    pub fn replace_all(&self, text: &str, replacement: &str) -> String {
        self.replace(text, replacement, usize::MAX).0
    }

    /// [`Regex::replace_all`] that reports an exhausted step budget instead of a
    /// partly replaced text.
    pub fn try_replace_all(&self, text: &str, replacement: &str) -> Result<String, MatchError> {
        match self.replace(text, replacement, usize::MAX) {
            (_, true) => Err(MatchError::BudgetExceeded),
            (out, false) => Ok(out),
        }
    }

    /// Replaces up to `limit` matches; the flag tells whether a search ran out of steps.
    fn replace(&self, text: &str, replacement: &str, limit: usize) -> (String, bool) {
        let pieces = parse_replacement(replacement);
        let mut m = Matcher::new(self, text);
        let mut out = String::with_capacity(text.len());
        let mut copied = 0;
        let mut next = Some(0);
        let mut count = 0;
        let mut exhausted = false;
        while let Some(from) = next {
            if count == limit {
                break;
            }
            match m.search(from) {
                Ok(true) => {}
                Ok(false) => break,
                Err(MatchError::BudgetExceeded) => {
                    exhausted = true;
                    break;
                }
            }
            let Some(whole) = m.group(0) else {
                break;
            };
            out.push_str(text.get(copied..whole.start).unwrap_or_default());
            expand(&pieces, text, |i| m.group(i), &mut out);
            copied = whole.end;
            count += 1;
            next = next_start(text, &whole);
        }
        out.push_str(text.get(copied..).unwrap_or_default());
        (out, exhausted)
    }
}

/// Where the search after `m` starts: its end, or one character further when it is
/// empty (`None` at the end of the text).
fn next_start(text: &str, m: &Range<usize>) -> Option<usize> {
    if m.start < m.end {
        return Some(m.end);
    }
    let c = text.get(m.end..)?.chars().next()?;
    Some(m.end + c.len_utf8())
}

/// Iterator over the matches of a regex in a text ([`Regex::find_iter`]).
pub struct FindIter<'r, 't> {
    matcher: Matcher<'r, 't>,
    next: Option<usize>,
    exhausted: bool,
}

impl FindIter<'_, '_> {
    /// Whether the iteration ended because a search ran out of steps (rather than
    /// because no match was left).
    pub fn exhausted(&self) -> bool {
        self.exhausted
    }
}

impl Iterator for FindIter<'_, '_> {
    type Item = Range<usize>;

    fn next(&mut self) -> Option<Range<usize>> {
        let from = self.next.take()?;
        match self.matcher.search(from) {
            Ok(true) => {
                let m = self.matcher.group(0)?;
                self.next = next_start(self.matcher.text, &m);
                Some(m)
            }
            Ok(false) => None,
            Err(MatchError::BudgetExceeded) => {
                self.exhausted = true;
                None
            }
        }
    }
}

/// The groups of one match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Captures {
    groups: Vec<Option<Range<usize>>>,
}

impl Captures {
    /// Byte range of group `i` (0: the whole match); `None` when the group did not
    /// take part in the match or does not exist.
    pub fn get(&self, i: usize) -> Option<Range<usize>> {
        self.groups.get(i).cloned().flatten()
    }

    /// Number of groups, group 0 included.
    pub fn len(&self) -> usize {
        self.groups.len()
    }

    /// Whether there are no groups at all (never for a match, which has group 0).
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Appends `replacement` to `out` with its references filled in from this match
    /// of `text`: `$0`…`$99` (at most two digits) and `${n}` (any number) insert a
    /// group, empty when it does not exist or did not take part; `$$` is a `$`; any
    /// other `$` is literal.
    pub fn expand(&self, text: &str, replacement: &str, out: &mut String) {
        expand(&parse_replacement(replacement), text, |i| self.get(i), out);
    }
}

/// Part of a replacement string.
enum Piece<'a> {
    Text(&'a str),
    Group(usize),
}

fn parse_replacement(rep: &str) -> Vec<Piece<'_>> {
    let b = rep.as_bytes();
    let digits = |from: usize, max: usize| {
        b.get(from..)
            .unwrap_or_default()
            .iter()
            .take(max)
            .take_while(|c| c.is_ascii_digit())
            .count()
    };
    // Digits only: a number too large for usize names no group.
    let number = |from: usize, len: usize| {
        rep.get(from..from + len)
            .and_then(|s| s.parse().ok())
            .unwrap_or(usize::MAX)
    };
    let mut pieces = Vec::new();
    let (mut literal, mut i) = (0, 0);
    while i < b.len() {
        if b.get(i) != Some(&b'$') {
            i += 1;
            continue;
        }
        let (group, end) = match b.get(i + 1) {
            Some(b'$') => {
                pieces.push(Piece::Text(rep.get(literal..=i).unwrap_or_default()));
                literal = i + 2;
                i += 2;
                continue;
            }
            Some(c) if c.is_ascii_digit() => {
                let n = digits(i + 1, 2);
                (number(i + 1, n), i + 1 + n)
            }
            Some(b'{') => {
                let n = digits(i + 2, usize::MAX);
                if n == 0 || b.get(i + 2 + n) != Some(&b'}') {
                    i += 1;
                    continue;
                }
                (number(i + 2, n), i + 3 + n)
            }
            _ => {
                i += 1;
                continue;
            }
        };
        pieces.push(Piece::Text(rep.get(literal..i).unwrap_or_default()));
        pieces.push(Piece::Group(group));
        literal = end;
        i = end;
    }
    pieces.push(Piece::Text(rep.get(literal..).unwrap_or_default()));
    pieces
}

fn expand(
    pieces: &[Piece<'_>],
    text: &str,
    group: impl Fn(usize) -> Option<Range<usize>>,
    out: &mut String,
) {
    for piece in pieces {
        match piece {
            Piece::Text(s) => out.push_str(s),
            Piece::Group(i) => {
                if let Some(r) = group(*i) {
                    out.push_str(text.get(r).unwrap_or_default());
                }
            }
        }
    }
}

/// `text` with every character that has a meaning in patterns escaped, so that it
/// matches itself literally.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if "\\.+*?()|[]{}^$/-".contains(c) {
            out.push('\\');
        }
        match c {
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

/// Backtracking work item.
#[derive(Clone, Copy)]
enum Job {
    /// Run from instruction `pc` at byte position `pos`.
    Try { pc: u32, pos: usize },
    /// Put a capture slot back while backtracking.
    Restore { slot: u32, old: usize },
}

/// The (split, position) states entered during the current search.
enum Memo {
    /// The program has no split: nothing to remember.
    Off,
    /// One bit per state, position-major; positions below `dirty` may have bits set.
    Dense {
        bits: Vec<u64>,
        splits: usize,
        dirty: usize,
    },
    Sparse(HashSet<u64>),
}

impl Memo {
    fn new(splits: usize, len: usize) -> Memo {
        if splits == 0 {
            return Memo::Off;
        }
        let bits = (splits as u64).saturating_mul(len as u64 + 1);
        if bits <= MAX_DENSE_BITS {
            Memo::Dense {
                bits: vec![0; usize::try_from(bits.div_ceil(64)).unwrap_or(0)],
                splits,
                dirty: 0,
            }
        } else {
            Memo::Sparse(HashSet::new())
        }
    }

    /// Forgets the states of the previous search from `from` on (positions before it
    /// are never entered again: searches only move forward).
    fn reset(&mut self, from: usize) {
        match self {
            Memo::Off => {}
            Memo::Dense {
                bits,
                splits,
                dirty,
            } => {
                if *dirty > from {
                    let lo = from * *splits / 64;
                    let hi = (*dirty * *splits).div_ceil(64).min(bits.len());
                    if let Some(words) = bits.get_mut(lo..hi) {
                        words.fill(0);
                    }
                }
                *dirty = 0;
            }
            Memo::Sparse(set) => set.clear(),
        }
    }

    /// Records that `split` is entered at `pos`; false when it already was.
    fn enter(&mut self, split: u32, pos: usize) -> bool {
        match self {
            Memo::Off => true,
            Memo::Dense {
                bits,
                splits,
                dirty,
            } => {
                let i = pos * *splits + split as usize;
                let Some(word) = bits.get_mut(i / 64) else {
                    return true;
                };
                let mask = 1u64 << (i % 64);
                if *word & mask != 0 {
                    return false;
                }
                *word |= mask;
                *dirty = (*dirty).max(pos + 1);
                true
            }
            // Splits stay below MAX_PROGRAM < 2^16.
            Memo::Sparse(set) => set.insert(((pos as u64) << 16) | u64::from(split)),
        }
    }
}

/// Matching state for one regex over one text, reused across the searches of an
/// iteration.
struct Matcher<'r, 't> {
    re: &'r Regex,
    text: &'t str,
    slots: Vec<usize>,
    stack: Vec<Job>,
    memo: Memo,
}

impl<'r, 't> Matcher<'r, 't> {
    fn new(re: &'r Regex, text: &'t str) -> Matcher<'r, 't> {
        Matcher {
            re,
            text,
            slots: vec![NONE; re.groups * 2],
            stack: Vec::new(),
            memo: Memo::new(re.splits, text.len()),
        }
    }

    /// The leftmost match starting at or after `from` (a character boundary); its
    /// groups are left in the slots.
    fn search(&mut self, from: usize) -> Result<bool, MatchError> {
        self.slots.fill(NONE);
        self.memo.reset(from);
        if self.re.anchored && from > 0 {
            return Ok(false);
        }
        let text = self.text;
        let mut steps = 0;
        let mut start = from;
        loop {
            if let Some(c) = self.re.first {
                match text.get(start..).and_then(|rest| rest.find(c)) {
                    Some(skip) => start += skip,
                    None => return Ok(false),
                }
            }
            if self.attempt(start, &mut steps)? {
                return Ok(true);
            }
            if self.re.anchored {
                return Ok(false);
            }
            match text.get(start..).and_then(|rest| rest.chars().next()) {
                Some(c) => start += c.len_utf8(),
                None => return Ok(false),
            }
        }
    }

    /// Runs the program from `start`. Every failed path restores the slots it set, so
    /// they are all unset again when this returns false.
    fn attempt(&mut self, start: usize, steps: &mut u64) -> Result<bool, MatchError> {
        let re = self.re;
        let text = self.text;
        self.stack.clear();
        self.stack.push(Job::Try { pc: 0, pos: start });
        while let Some(job) = self.stack.pop() {
            let (mut pc, mut pos) = match job {
                Job::Restore { slot, old } => {
                    if let Some(s) = self.slots.get_mut(slot as usize) {
                        *s = old;
                    }
                    continue;
                }
                Job::Try { pc, pos } => (pc, pos),
            };
            loop {
                *steps += 1;
                if *steps > re.step_limit {
                    return Err(MatchError::BudgetExceeded);
                }
                let Some(&inst) = re.prog.get(pc as usize) else {
                    break;
                };
                match inst {
                    Inst::Char(c) => match char_at(text, pos) {
                        Some(x) if x == c => pos += x.len_utf8(),
                        _ => break,
                    },
                    Inst::Fold(c) => match char_at(text, pos) {
                        Some(x) if lower1(x) == c => pos += x.len_utf8(),
                        _ => break,
                    },
                    Inst::Any => match char_at(text, pos) {
                        Some(x) if x != '\n' => pos += x.len_utf8(),
                        _ => break,
                    },
                    Inst::Class(i) => match (char_at(text, pos), re.classes.get(i as usize)) {
                        (Some(x), Some(class)) if class.matches(x, re.fold) => pos += x.len_utf8(),
                        _ => break,
                    },
                    Inst::Assert(a) => {
                        if !holds(a, text, pos) {
                            break;
                        }
                    }
                    Inst::Split {
                        first,
                        second,
                        memo,
                    } => {
                        if !self.memo.enter(memo, pos) {
                            break;
                        }
                        self.stack.push(Job::Try { pc: second, pos });
                        pc = first;
                        continue;
                    }
                    Inst::Jump(target) => {
                        pc = target;
                        continue;
                    }
                    Inst::Save(slot) => {
                        let Some(s) = self.slots.get_mut(slot as usize) else {
                            break;
                        };
                        self.stack.push(Job::Restore { slot, old: *s });
                        *s = pos;
                    }
                    Inst::Match => return Ok(true),
                }
                pc += 1;
            }
        }
        Ok(false)
    }

    /// Byte range of group `i` of the last match.
    fn group(&self, i: usize) -> Option<Range<usize>> {
        let slot = i.checked_mul(2)?;
        let start = *self.slots.get(slot)?;
        let end = *self.slots.get(slot.checked_add(1)?)?;
        (start != NONE && end != NONE && start <= end).then_some(start..end)
    }

    fn captures(&self) -> Captures {
        Captures {
            groups: (0..self.re.groups).map(|i| self.group(i)).collect(),
        }
    }
}

/// The character starting at byte `pos`.
fn char_at(text: &str, pos: usize) -> Option<char> {
    text.get(pos..)?.chars().next()
}

fn holds(a: Assertion, text: &str, pos: usize) -> bool {
    match a {
        Assertion::Start => pos == 0,
        Assertion::End => pos == text.len(),
        Assertion::WordBoundary => at_word_boundary(text, pos),
        Assertion::NotWordBoundary => !at_word_boundary(text, pos),
    }
}

fn at_word_boundary(text: &str, pos: usize) -> bool {
    let before = text
        .get(..pos)
        .and_then(|t| t.chars().next_back())
        .is_some_and(is_word);
    let after = text
        .get(pos..)
        .and_then(|t| t.chars().next())
        .is_some_and(is_word);
    before != after
}

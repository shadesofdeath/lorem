//! Format-string engine for playlist group headers and columns (README §15,
//! §7.4/§7.5; expressions, filters and conditionals since Faz 19), e.g.
//! `%album artist% – %album%[ (%date%)]` or `{album artist} – {album}[ ({date:year})]`.
//!
//! Syntax:
//! - `%field%` inserts a field; names are case-insensitive and trimmed.
//!   `%album artist%` falls back to `%artist%` when empty.
//! - `[ ... ]` is an optional block, omitted when any field or expression directly
//!   inside it is empty or missing. Nested blocks and conditionals decide for
//!   themselves (a missing field in an inner block only drops the inner block); a
//!   block without fields is always shown.
//! - `{expr}` inserts an expression:
//!   - `{artist}` is a field, like `%artist%`;
//!   - `{album artist|artist|"Unknown"}` is the first alternative that is not
//!     empty; `"…"` is literal text (`\"` and `\\` inside), and so is a number;
//!   - `{title:upper}`, `{tracknumber:pad(2)}`, `{date:year}` apply filters from
//!     left to right ([`FILTERS`]); filter arguments are numbers or quoted text.
//! - `{if cond}…{else}…{end}` is a conditional. `cond` is an expression (true when
//!   it is not empty), optionally negated with `not` or `!`, or a comparison with
//!   `=`, `!=`, `<`, `<=`, `>`, `>=`: numeric when both sides are numbers,
//!   otherwise case-insensitive text; an empty side is only equal to another empty
//!   side and never less or greater. Bare words are fields, so text to compare
//!   with is quoted: `{if codec = "FLAC"}`. `{else}` is optional; an `{if}`
//!   without `{end}` closes with its block.
//! - `%%`, `{{` and `}}` are a literal `%`, `{` and `}`. A `%` with no closing `%`
//!   before the next `[`, `]`, `{`, `}` or line break, unbalanced `[` / `]`, and a
//!   `{` whose text up to its `}` on the same line is not an expression are literal
//!   text: parsing never fails, and [`Format::parse_checked`] lists what it did not
//!   understand.
//!
//! Values consisting only of whitespace count as empty.

use std::cmp::Ordering;

/// Supplies field values to [`Format::eval`].
pub trait FieldSource {
    /// Value of `name` (lowercase, e.g. `"album artist"`, `"date"`), if any.
    fn field(&self, name: &str) -> Option<String>;
}

/// The filters of `{field:filter}` for help texts: (name, arguments, example).
pub const FILTERS: &[(&str, &str, &str)] = &[
    ("upper", "", "Low Tide → LOW TIDE"),
    ("lower", "", "Low Tide → low tide"),
    ("caps", "", "low tide radio → Low Tide Radio"),
    ("trim", "", "\"  a  \" → \"a\""),
    ("pad", "(n, \"c\")", "3 → 03 (pad(2))"),
    ("num", "", "03/12 → 3, Disc 2 → 2"),
    ("left", "(n)", "Northern → Nor (left(3))"),
    ("right", "(n)", "2019-05-04 → 04 (right(2))"),
    ("first", "", "Northern → N"),
    ("initial", "", "The Beatles → B, 2Pac → #"),
    ("year", "", "2019-05-04 → 2019"),
    (
        "replace",
        "(\"from\", \"to\")",
        "a/b → a-b (replace(\"/\", \"-\"))",
    ),
    ("default", "(\"text\")", "(empty) → text"),
    ("prefix", "(\"text\")", "2019 → (2019 (prefix(\"(\"))"),
    ("suffix", "(\"text\")", "2019 → 2019) (suffix(\")\"))"),
    ("nothe", "", "The Beatles → Beatles"),
    ("swapthe", "", "The Beatles → Beatles, The"),
    ("ascii", "", "Çığ Ünlü → Cig Unlu"),
    ("safe", "", "AC/DC: Live? → AC_DC_ Live_"),
    ("len", "", "Lorem → 5"),
];

/// The largest count `pad`, `left` and `right` take.
const MAX_COUNT: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Node {
    Text(String),
    /// `%name%`.
    Field(String),
    /// `{expr}`.
    Expr(Expr),
    Block(Vec<Node>),
    If(Box<IfNode>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IfNode {
    cond: Cond,
    then: Vec<Node>,
    otherwise: Vec<Node>,
}

/// Alternatives separated by `|`: the first one that is not empty is the value.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Expr {
    alts: Vec<Alt>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Alt {
    atom: Atom,
    filters: Vec<Filter>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Atom {
    Field(String),
    Literal(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Filter {
    name: FilterName,
    args: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilterName {
    Upper,
    Lower,
    Caps,
    Trim,
    Pad,
    Num,
    Left,
    Right,
    First,
    Initial,
    Year,
    Replace,
    Default,
    Prefix,
    Suffix,
    NoThe,
    SwapThe,
    Ascii,
    Safe,
    Len,
    /// Not a filter: reported by [`Format::parse_checked`], ignored by `eval`.
    Unknown,
}

impl FilterName {
    fn of(name: &str) -> FilterName {
        match name {
            "upper" => FilterName::Upper,
            "lower" => FilterName::Lower,
            "caps" => FilterName::Caps,
            "trim" => FilterName::Trim,
            "pad" => FilterName::Pad,
            "num" => FilterName::Num,
            "left" => FilterName::Left,
            "right" => FilterName::Right,
            "first" => FilterName::First,
            "initial" => FilterName::Initial,
            "year" => FilterName::Year,
            "replace" => FilterName::Replace,
            "default" => FilterName::Default,
            "prefix" => FilterName::Prefix,
            "suffix" => FilterName::Suffix,
            "nothe" => FilterName::NoThe,
            "swapthe" => FilterName::SwapThe,
            "ascii" => FilterName::Ascii,
            "safe" => FilterName::Safe,
            "len" => FilterName::Len,
            _ => FilterName::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Cond {
    negate: bool,
    left: Expr,
    cmp: Option<(Op, Expr)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

/// Something [`Format::parse_checked`] did not understand (kept as literal text)
/// or that has no effect, at byte offset `pos` of the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub pos: usize,
    pub kind: ProblemKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProblemKind {
    /// A `{` without a closing `}` on the same line.
    UnclosedBrace,
    /// The text between `{` and `}` is not an expression.
    BadExpression,
    /// A filter that does not exist (ignored).
    UnknownFilter(String),
    /// `{else}` or `{end}` without an open `{if}`, or a second `{else}`.
    StrayKeyword,
    /// `{if}` without `{end}`: it closes with its block.
    UnclosedIf,
    /// A `[` without `]` or a `]` without `[`.
    UnbalancedBracket,
}

/// A compiled format string; parse once, evaluate many times.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Format {
    nodes: Vec<Node>,
}

impl Format {
    /// Compiles `src`. Never fails: malformed syntax is kept as literal text.
    pub fn parse(src: &str) -> Format {
        Format::parse_checked(src).0
    }

    /// Compiles `src` and lists, in source order, what was not understood (kept
    /// as literal text) or has no effect.
    pub fn parse_checked(src: &str) -> (Format, Vec<Problem>) {
        let mut p = Parser {
            root: Vec::new(),
            frames: Vec::new(),
            problems: Vec::new(),
        };
        p.run(src);
        let mut problems = p.problems;
        problems.sort_by_key(|q| q.pos);
        (Format { nodes: p.root }, problems)
    }

    /// Evaluates the format against `src`.
    pub fn eval(&self, src: &dyn FieldSource) -> String {
        let mut out = String::new();
        eval_nodes(&self.nodes, src, &mut out);
        out
    }

    /// Distinct field names referenced (lowercase), in order of first
    /// appearance. When `album artist` is referenced, `artist` is listed right
    /// after it (unless already present) because it is the fallback source.
    pub fn fields(&self) -> Vec<String> {
        let mut out = Vec::new();
        collect_fields(&self.nodes, &mut out);
        if let Some(pos) = out.iter().position(|f| f == "album artist") {
            if !out.iter().any(|f| f == "artist") {
                out.insert(pos + 1, "artist".to_string());
            }
        }
        out
    }
}

/// Compiles and evaluates `fmt` in one step.
pub fn format(fmt: &str, src: &dyn FieldSource) -> String {
    Format::parse(fmt).eval(src)
}

/// An open `[` block or `{if}` while parsing.
enum Frame {
    Block {
        children: Vec<Node>,
        pos: usize,
    },
    If {
        cond: Cond,
        then: Vec<Node>,
        /// `Some` after `{else}`.
        otherwise: Option<Vec<Node>>,
        pos: usize,
    },
}

struct Parser {
    root: Vec<Node>,
    /// Open blocks and conditionals, innermost last.
    frames: Vec<Frame>,
    problems: Vec<Problem>,
}

impl Parser {
    /// The node list new content goes into.
    fn current(&mut self) -> &mut Vec<Node> {
        match self.frames.last_mut() {
            Some(Frame::Block { children, .. }) => children,
            Some(Frame::If {
                otherwise: Some(o), ..
            }) => o,
            Some(Frame::If { then, .. }) => then,
            None => &mut self.root,
        }
    }

    fn text(&mut self, s: &str) {
        push_text(self.current(), s);
    }

    /// `{inner}` as literal text.
    fn verbatim(&mut self, inner: &str) {
        self.text("{");
        self.text(inner);
        self.text("}");
    }

    fn problem(&mut self, pos: usize, kind: ProblemKind) {
        self.problems.push(Problem { pos, kind });
    }

    fn run(&mut self, src: &str) {
        let mut pos = 0;
        while let Some(c) = src.get(pos..).and_then(|r| r.chars().next()) {
            let start = pos;
            pos += c.len_utf8();
            let after = src.get(pos..).unwrap_or_default();
            match c {
                '%' => pos += self.percent(after),
                '{' => pos += self.open_brace(start, after),
                '}' => {
                    if after.starts_with('}') {
                        pos += 1;
                    }
                    self.text("}");
                }
                '[' => self.frames.push(Frame::Block {
                    children: Vec::new(),
                    pos: start,
                }),
                ']' => self.close_block(start),
                _ => {
                    let mut buf = [0u8; 4];
                    self.text(c.encode_utf8(&mut buf));
                }
            }
        }
        // Whatever is still open closes at the end.
        while let Some(frame) = self.frames.last() {
            if let Frame::If { pos, .. } = frame {
                let p = *pos;
                self.problem(p, ProblemKind::UnclosedIf);
                self.close_if();
            } else {
                self.flatten_block();
            }
        }
    }

    /// A `%` was read and `after` follows it; returns the bytes of `after` used.
    fn percent(&mut self, after: &str) -> usize {
        if after.starts_with('%') {
            self.text("%");
            return 1;
        }
        let Some(end) = field_end(after) else {
            self.text("%");
            return 0;
        };
        let raw = after.get(..end).unwrap_or_default();
        let name = normalize_name(raw);
        if name.is_empty() {
            // `% %` names nothing: keep it verbatim.
            self.text("%");
            self.text(raw);
            self.text("%");
        } else {
            self.current().push(Node::Field(name));
        }
        end + 1
    }

    /// A `{` was read at byte `start` and `after` follows it; returns the bytes of
    /// `after` used.
    fn open_brace(&mut self, start: usize, after: &str) -> usize {
        if after.starts_with('{') {
            self.text("{");
            return 1;
        }
        let Some(end) = brace_end(after) else {
            self.problem(start, ProblemKind::UnclosedBrace);
            self.text("{");
            return 0;
        };
        self.brace(start, after.get(..end).unwrap_or_default());
        end + 1
    }

    /// The text `inner` of `{…}` that starts at byte `pos`.
    fn brace(&mut self, pos: usize, inner: &str) {
        let t = inner.trim();
        match t.to_lowercase().as_str() {
            "else" => return self.keyword(pos, inner, false),
            "end" => return self.keyword(pos, inner, true),
            "if" => {
                self.problem(pos, ProblemKind::BadExpression);
                self.verbatim(inner);
                return;
            }
            _ => {}
        }
        let mut unknown = Vec::new();
        if let Some(rest) = strip_keyword(t, "if") {
            match parse_cond(rest, &mut unknown) {
                Some(cond) => {
                    self.report_unknown(pos, unknown);
                    self.frames.push(Frame::If {
                        cond,
                        then: Vec::new(),
                        otherwise: None,
                        pos,
                    });
                }
                None => {
                    self.problem(pos, ProblemKind::BadExpression);
                    self.verbatim(inner);
                }
            }
            return;
        }
        match parse_expr(t, &mut unknown) {
            Some(e) => {
                self.report_unknown(pos, unknown);
                self.current().push(Node::Expr(e));
            }
            None => {
                self.problem(pos, ProblemKind::BadExpression);
                self.verbatim(inner);
            }
        }
    }

    fn report_unknown(&mut self, pos: usize, names: Vec<String>) {
        for name in names {
            self.problem(pos, ProblemKind::UnknownFilter(name));
        }
    }

    /// `{end}` (`end`) or `{else}` at byte `pos`. Blocks opened inside the `{if}`
    /// and still open become literal text.
    fn keyword(&mut self, pos: usize, inner: &str, end: bool) {
        let open_if = self
            .frames
            .iter()
            .rposition(|f| matches!(f, Frame::If { .. }));
        let at = match open_if {
            Some(at) if end => at,
            Some(at) => match self.frames.get(at) {
                Some(Frame::If {
                    otherwise: None, ..
                }) => at,
                _ => {
                    // A second `{else}`.
                    self.problem(pos, ProblemKind::StrayKeyword);
                    self.verbatim(inner);
                    return;
                }
            },
            None => {
                self.problem(pos, ProblemKind::StrayKeyword);
                self.verbatim(inner);
                return;
            }
        };
        let open_blocks = self.frames.len().saturating_sub(at + 1);
        for _ in 0..open_blocks {
            self.flatten_block();
        }
        if end {
            self.close_if();
        } else if let Some(Frame::If { otherwise, .. }) = self.frames.last_mut() {
            *otherwise = Some(Vec::new());
        }
    }

    /// `]` at byte `pos`: closes the innermost block, and the `{if}`s opened inside
    /// it.
    fn close_block(&mut self, pos: usize) {
        let open_block = self
            .frames
            .iter()
            .rposition(|f| matches!(f, Frame::Block { .. }));
        let Some(at) = open_block else {
            self.problem(pos, ProblemKind::UnbalancedBracket);
            self.text("]");
            return;
        };
        let open_ifs = self.frames.len().saturating_sub(at + 1);
        for _ in 0..open_ifs {
            if let Some(Frame::If { pos: p, .. }) = self.frames.last() {
                let p = *p;
                self.problem(p, ProblemKind::UnclosedIf);
            }
            self.close_if();
        }
        match self.frames.pop() {
            Some(Frame::Block { children, .. }) => self.current().push(Node::Block(children)),
            Some(other) => self.frames.push(other),
            None => {}
        }
    }

    /// Closes the innermost frame when it is an `{if}`.
    fn close_if(&mut self) {
        match self.frames.pop() {
            Some(Frame::If {
                cond,
                then,
                otherwise,
                ..
            }) => {
                let node = Node::If(Box::new(IfNode {
                    cond,
                    then,
                    otherwise: otherwise.unwrap_or_default(),
                }));
                self.current().push(node);
            }
            Some(other) => self.frames.push(other),
            None => {}
        }
    }

    /// Closes the innermost frame when it is a `[` block that has no `]`: the
    /// bracket becomes text and the block's contents join the parent.
    fn flatten_block(&mut self) {
        match self.frames.pop() {
            Some(Frame::Block { children, pos }) => {
                self.problem(pos, ProblemKind::UnbalancedBracket);
                let parent = self.current();
                push_text(parent, "[");
                for node in children {
                    push_node(parent, node);
                }
            }
            Some(other) => self.frames.push(other),
            None => {}
        }
    }
}

/// `rest` when `t` is `keyword` followed by whitespace (ASCII case-insensitive).
fn strip_keyword<'a>(t: &'a str, keyword: &str) -> Option<&'a str> {
    let head = t.get(..keyword.len())?;
    let rest = t.get(keyword.len()..)?;
    if head.eq_ignore_ascii_case(keyword) && rest.starts_with(char::is_whitespace) {
        Some(rest.trim_start())
    } else {
        None
    }
}

/// Lowercase and trimmed, inner whitespace collapsed to single spaces.
fn normalize_name(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Appends text, merging with a preceding text node.
fn push_text(nodes: &mut Vec<Node>, s: &str) {
    if s.is_empty() {
        return;
    }
    if let Some(Node::Text(last)) = nodes.last_mut() {
        last.push_str(s);
    } else {
        nodes.push(Node::Text(s.to_string()));
    }
}

fn push_node(nodes: &mut Vec<Node>, node: Node) {
    match node {
        Node::Text(t) => push_text(nodes, &t),
        other => nodes.push(other),
    }
}

/// Byte offset of the `%` that closes a field name starting at `s`, unless a
/// bracket, brace or line break comes first.
fn field_end(s: &str) -> Option<usize> {
    for (i, c) in s.char_indices() {
        match c {
            '%' => return Some(i),
            '[' | ']' | '{' | '}' | '\r' | '\n' => return None,
            _ => {}
        }
    }
    None
}

/// Tracks quoted text while scanning an expression character by character.
#[derive(Default)]
struct Quotes {
    in_str: bool,
    escaped: bool,
}

impl Quotes {
    /// Whether `c` is part of quoted text (the quotes themselves included).
    fn quoted(&mut self, c: char) -> bool {
        if self.in_str {
            if self.escaped {
                self.escaped = false;
            } else if c == '\\' {
                self.escaped = true;
            } else if c == '"' {
                self.in_str = false;
            }
            return true;
        }
        if c == '"' {
            self.in_str = true;
            return true;
        }
        false
    }
}

/// Byte offset of the `}` closing a `{` whose text starts at `s`: the first `}`
/// outside quotes and parentheses, unless a line break comes first.
fn brace_end(s: &str) -> Option<usize> {
    let mut q = Quotes::default();
    let mut depth = 0u32;
    for (i, c) in s.char_indices() {
        if c == '\r' || c == '\n' {
            return None;
        }
        if q.quoted(c) {
            continue;
        }
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '}' if depth == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

/// Splits `s` at `sep` outside quotes and parentheses.
fn split_top(s: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut q = Quotes::default();
    let mut depth = 0u32;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        if q.quoted(c) {
            continue;
        }
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if c == sep && depth == 0 => {
                parts.push(s.get(start..i).unwrap_or_default());
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(s.get(start..).unwrap_or_default());
    parts
}

/// The text of `t` when it is exactly one quoted literal (`\"`, `\\` inside).
fn parse_string(t: &str) -> Option<String> {
    let mut chars = t.chars();
    if chars.next() != Some('"') {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    for c in chars.by_ref() {
        if escaped {
            out.push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            return chars.as_str().trim().is_empty().then_some(out);
        } else {
            out.push(c);
        }
    }
    None
}

/// `12`, `-3`, `4.5`: an optional minus, digits and at most one dot.
fn is_number(t: &str) -> bool {
    let digits = t.strip_prefix('-').unwrap_or(t);
    digits.chars().any(|c| c.is_ascii_digit())
        && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
        && digits.matches('.').count() <= 1
}

fn parse_atom(s: &str) -> Option<Atom> {
    let t = s.trim();
    if t.starts_with('"') {
        return parse_string(t).map(Atom::Literal);
    }
    if is_number(t) {
        return Some(Atom::Literal(t.to_string()));
    }
    let name = normalize_name(t);
    let bad = name.is_empty()
        || name.contains([
            '"', '(', ')', '{', '}', '[', ']', '%', '!', '=', '<', '>', ',', '\\',
        ]);
    if bad {
        None
    } else {
        Some(Atom::Field(name))
    }
}

/// `("a", 2)` → `["a", "2"]`: quoted text or bare words separated by commas.
fn parse_args(s: &str) -> Option<Vec<String>> {
    let inner = s.trim().strip_prefix('(')?.strip_suffix(')')?;
    if inner.trim().is_empty() {
        return Some(Vec::new());
    }
    split_top(inner, ',')
        .into_iter()
        .map(|a| {
            let a = a.trim();
            if a.starts_with('"') {
                parse_string(a)
            } else if a.is_empty() || a.contains(['"', '(', ')']) {
                None
            } else {
                Some(a.to_string())
            }
        })
        .collect()
}

/// One filter; names that are not filters are added to `unknown`.
fn parse_filter(s: &str, unknown: &mut Vec<String>) -> Option<Filter> {
    let t = s.trim();
    let (name, args) = match t.find('(') {
        Some(i) => (t.get(..i)?, parse_args(t.get(i..)?)?),
        None => (t, Vec::new()),
    };
    let name = name.trim().to_lowercase();
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let kind = FilterName::of(&name);
    if kind == FilterName::Unknown {
        unknown.push(name);
    }
    Some(Filter { name: kind, args })
}

fn parse_expr(s: &str, unknown: &mut Vec<String>) -> Option<Expr> {
    let mut alts = Vec::new();
    for alt in split_top(s, '|') {
        let mut parts = split_top(alt, ':').into_iter();
        let atom = parse_atom(parts.next()?)?;
        let filters = parts
            .map(|f| parse_filter(f, unknown))
            .collect::<Option<Vec<_>>>()?;
        alts.push(Alt { atom, filters });
    }
    if alts.is_empty() {
        None
    } else {
        Some(Expr { alts })
    }
}

/// The first comparison operator of `t` outside quotes and parentheses: (byte
/// offset, operator, its length in bytes).
fn find_op(t: &str) -> Option<(usize, Op, usize)> {
    let mut q = Quotes::default();
    let mut depth = 0u32;
    let bytes = t.as_bytes();
    for (i, c) in t.char_indices() {
        if q.quoted(c) {
            continue;
        }
        let eq_next = bytes.get(i + 1) == Some(&b'=');
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth > 0 => {}
            '!' if eq_next => return Some((i, Op::Ne, 2)),
            '<' if eq_next => return Some((i, Op::Le, 2)),
            '>' if eq_next => return Some((i, Op::Ge, 2)),
            '=' if eq_next => return Some((i, Op::Eq, 2)),
            '=' => return Some((i, Op::Eq, 1)),
            '<' => return Some((i, Op::Lt, 1)),
            '>' => return Some((i, Op::Gt, 1)),
            _ => {}
        }
    }
    None
}

fn parse_cond(s: &str, unknown: &mut Vec<String>) -> Option<Cond> {
    let mut t = s.trim();
    let mut negate = false;
    if let Some(rest) = strip_keyword(t, "not") {
        negate = true;
        t = rest;
    } else if let Some(rest) = t.strip_prefix('!') {
        negate = true;
        t = rest.trim_start();
    }
    let (left, cmp) = match find_op(t) {
        Some((i, op, len)) => (
            parse_expr(t.get(..i)?, unknown)?,
            Some((op, parse_expr(t.get(i + len..)?, unknown)?)),
        ),
        None => (parse_expr(t, unknown)?, None),
    };
    Some(Cond { negate, left, cmp })
}

/// Appends the evaluation of `nodes` to `out`; returns `false` when a field or
/// expression directly in `nodes` was empty (nested blocks and conditionals do
/// not count).
fn eval_nodes(nodes: &[Node], src: &dyn FieldSource, out: &mut String) -> bool {
    let mut complete = true;
    for node in nodes {
        match node {
            Node::Text(t) => out.push_str(t),
            Node::Field(name) => match lookup(src, name) {
                Some(v) => out.push_str(&v),
                None => complete = false,
            },
            Node::Expr(e) => match eval_expr(e, src) {
                Some(v) => out.push_str(&v),
                None => complete = false,
            },
            Node::Block(children) => {
                let mut inner = String::new();
                if eval_nodes(children, src, &mut inner) {
                    out.push_str(&inner);
                }
            }
            Node::If(n) => {
                let branch = if eval_cond(&n.cond, src) {
                    &n.then
                } else {
                    &n.otherwise
                };
                eval_nodes(branch, src, out);
            }
        }
    }
    complete
}

/// The first alternative of `e` that is not blank after its filters.
fn eval_expr(e: &Expr, src: &dyn FieldSource) -> Option<String> {
    for alt in &e.alts {
        let base = match &alt.atom {
            Atom::Field(name) => lookup(src, name).unwrap_or_default(),
            Atom::Literal(s) => s.clone(),
        };
        let v = alt.filters.iter().fold(base, |v, f| apply(f, v));
        if !v.trim().is_empty() {
            return Some(v);
        }
    }
    None
}

fn eval_cond(c: &Cond, src: &dyn FieldSource) -> bool {
    let left = eval_expr(&c.left, src);
    let result = match &c.cmp {
        None => left.is_some(),
        Some((op, right)) => compare(left.as_deref(), *op, eval_expr(right, src).as_deref()),
    };
    result != c.negate
}

/// Compares two values (`None`: empty): numerically when both are numbers,
/// otherwise as case-insensitive text. An empty value is only equal to another
/// empty value and never less or greater than anything.
fn compare(a: Option<&str>, op: Op, b: Option<&str>) -> bool {
    let (a, b) = match (a, b) {
        (Some(a), Some(b)) => (a.trim(), b.trim()),
        (None, None) => return op == Op::Eq,
        _ => return op == Op::Ne,
    };
    let ord = match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(x), Ok(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
        _ => crate::util::text::fold(a).cmp(&crate::util::text::fold(b)),
    };
    match op {
        Op::Eq => ord == Ordering::Equal,
        Op::Ne => ord != Ordering::Equal,
        Op::Lt => ord == Ordering::Less,
        Op::Le => ord != Ordering::Greater,
        Op::Gt => ord == Ordering::Greater,
        Op::Ge => ord != Ordering::Less,
    }
}

/// Applies one filter. Filters that add text (`pad`, `prefix`, `suffix`) leave
/// an empty value empty, so optional blocks keep working; `default` fills it.
fn apply(f: &Filter, v: String) -> String {
    let arg = |i: usize| f.args.get(i).map_or("", String::as_str);
    let count = |i: usize, default: usize| {
        f.args
            .get(i)
            .and_then(|a| a.trim().parse::<usize>().ok())
            .unwrap_or(default)
            .min(MAX_COUNT)
    };
    let blank = v.trim().is_empty();
    match f.name {
        FilterName::Upper => v.to_uppercase(),
        FilterName::Lower => v.to_lowercase(),
        FilterName::Caps => crate::util::text::title_case(&v),
        FilterName::Trim => v.trim().to_string(),
        FilterName::Pad => {
            let n = count(0, 2);
            let fill = arg(1).chars().next().unwrap_or('0');
            let len = v.chars().count();
            if blank || len >= n {
                v
            } else {
                let mut out: String = std::iter::repeat_n(fill, n - len).collect();
                out.push_str(&v);
                out
            }
        }
        FilterName::Num => {
            let digits: String = v
                .chars()
                .skip_while(|c| !c.is_ascii_digit())
                .take_while(char::is_ascii_digit)
                .collect();
            match digits.trim_start_matches('0') {
                "" if digits.is_empty() => String::new(),
                "" => "0".to_string(),
                d => d.to_string(),
            }
        }
        FilterName::Left => v.chars().take(count(0, 1)).collect(),
        FilterName::Right => {
            let n = count(0, 1);
            let len = v.chars().count();
            v.chars().skip(len.saturating_sub(n)).collect()
        }
        FilterName::First => v.chars().next().map(String::from).unwrap_or_default(),
        FilterName::Initial => match strip_the(v.trim()).chars().next() {
            Some(c) if c.is_alphabetic() => c.to_uppercase().collect(),
            Some(_) => "#".to_string(),
            None => String::new(),
        },
        FilterName::Year => year_of(&v),
        FilterName::Replace => {
            let from = arg(0);
            if from.is_empty() {
                v
            } else {
                v.replace(from, arg(1))
            }
        }
        FilterName::Default => {
            if blank {
                arg(0).to_string()
            } else {
                v
            }
        }
        FilterName::Prefix => {
            if blank {
                v
            } else {
                format!("{}{v}", arg(0))
            }
        }
        FilterName::Suffix => {
            if blank {
                v
            } else {
                format!("{v}{}", arg(0))
            }
        }
        FilterName::NoThe => strip_the(&v).to_string(),
        FilterName::SwapThe => match split_the(&v) {
            Some((the, rest)) => format!("{rest}, {the}"),
            None => v,
        },
        FilterName::Ascii => ascii_fold(&v),
        FilterName::Safe => safe_file_name(&v),
        FilterName::Len => v.chars().count().to_string(),
        FilterName::Unknown => v,
    }
}

/// ("The", rest) when `s` starts with the article "The" and a space (any case).
fn split_the(s: &str) -> Option<(&str, &str)> {
    let head = s.get(..3)?;
    let rest = s.get(3..)?;
    if !head.eq_ignore_ascii_case("the") || !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim_start();
    if rest.is_empty() {
        None
    } else {
        Some((head, rest))
    }
}

/// `s` without a leading "The ".
fn strip_the(s: &str) -> &str {
    split_the(s).map_or(s, |(_, rest)| rest)
}

/// The first four digits of the first run of four or more digits ("2019-05-04"
/// and "20190504" → "2019"), or empty.
fn year_of(s: &str) -> String {
    let mut run = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() {
            run.push(c);
        } else if run.len() >= 4 {
            break;
        } else {
            run.clear();
        }
    }
    if run.len() >= 4 {
        run.chars().take(4).collect()
    } else {
        String::new()
    }
}

/// Latin letters with diacritics (Turkish included) as plain ASCII letters;
/// other characters are kept.
pub fn ascii_fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match ascii_char(c) {
            Some(r) => out.push_str(r),
            None => out.push(c),
        }
    }
    out
}

fn ascii_char(c: char) -> Option<&'static str> {
    Some(match c {
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ā' | 'Ă' | 'Ą' => "A",
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
        'Æ' => "AE",
        'æ' => "ae",
        'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' => "C",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'Ď' | 'Đ' | 'Ð' => "D",
        'ď' | 'đ' | 'ð' => "d",
        'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ė' | 'Ę' | 'Ě' => "E",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => "e",
        'Ĝ' | 'Ğ' | 'Ġ' | 'Ģ' => "G",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'Ì' | 'Í' | 'Î' | 'Ï' | 'Ī' | 'Į' | 'İ' => "I",
        'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' | 'ı' => "i",
        'Ĺ' | 'Ļ' | 'Ľ' | 'Ł' => "L",
        'ĺ' | 'ļ' | 'ľ' | 'ł' => "l",
        'Ñ' | 'Ń' | 'Ņ' | 'Ň' => "N",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'Ō' | 'Ő' => "O",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => "o",
        'Œ' => "OE",
        'œ' => "oe",
        'Ŕ' | 'Ř' => "R",
        'ŕ' | 'ř' => "r",
        'Ś' | 'Ş' | 'Š' | 'Ș' => "S",
        'ś' | 'ş' | 'š' | 'ș' => "s",
        'ß' => "ss",
        'Ţ' | 'Ť' | 'Ț' => "T",
        'ţ' | 'ť' | 'ț' => "t",
        'Þ' => "Th",
        'þ' => "th",
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ū' | 'Ů' | 'Ű' | 'Ų' => "U",
        'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' | 'ų' => "u",
        'Ý' | 'Ÿ' => "Y",
        'ý' | 'ÿ' => "y",
        'Ź' | 'Ż' | 'Ž' => "Z",
        'ź' | 'ż' | 'ž' => "z",
        _ => return None,
    })
}

/// `s` usable as one Windows file or folder name: `<>:"/\|?*` and control
/// characters become `_`, surrounding spaces and trailing dots go, and a
/// reserved device name (`CON`, `NUL`, `COM1`, …, with or without an extension)
/// gets a `_` after the name: `com3.txt` → `com3_.txt`.
pub fn safe_file_name(s: &str) -> String {
    let mapped: String = s
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let mut out = mapped.trim().trim_end_matches(['.', ' ']).to_string();
    let stem_len = out.find('.').unwrap_or(out.len());
    let stem = out
        .get(..stem_len)
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let numbered = stem.len() == 4
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem
            .as_bytes()
            .get(3)
            .is_some_and(|b| (b'1'..=b'9').contains(b));
    if numbered || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        out.insert(stem_len, '_');
    }
    out
}

/// Non-blank value of `name`; `album artist` falls back to `artist`.
fn lookup(src: &dyn FieldSource, name: &str) -> Option<String> {
    let value = src.field(name).filter(|v| !v.trim().is_empty());
    if value.is_none() && name == "album artist" {
        return src.field("artist").filter(|v| !v.trim().is_empty());
    }
    value
}

fn collect_expr_fields(e: &Expr, out: &mut Vec<String>) {
    for alt in &e.alts {
        if let Atom::Field(name) = &alt.atom {
            if !out.contains(name) {
                out.push(name.clone());
            }
        }
    }
}

fn collect_fields(nodes: &[Node], out: &mut Vec<String>) {
    for node in nodes {
        match node {
            Node::Text(_) => {}
            Node::Field(name) => {
                if !out.contains(name) {
                    out.push(name.clone());
                }
            }
            Node::Expr(e) => collect_expr_fields(e, out),
            Node::Block(children) => collect_fields(children, out),
            Node::If(n) => {
                collect_expr_fields(&n.cond.left, out);
                if let Some((_, right)) = &n.cond.cmp {
                    collect_expr_fields(right, out);
                }
                collect_fields(&n.then, out);
                collect_fields(&n.otherwise, out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// Test source backed by a map; records every lookup.
    #[derive(Default)]
    struct Src {
        map: HashMap<String, String>,
        asked: RefCell<Vec<String>>,
    }

    impl Src {
        fn new(pairs: &[(&str, &str)]) -> Src {
            Src {
                map: pairs
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
                asked: RefCell::new(Vec::new()),
            }
        }
    }

    impl FieldSource for Src {
        fn field(&self, name: &str) -> Option<String> {
            self.asked.borrow_mut().push(name.to_string());
            self.map.get(name).cloned()
        }
    }

    const GROUP: &str = "%album artist% – %album%[ (%date%)]";

    fn album() -> Src {
        Src::new(&[
            ("album artist", "Northern Static"),
            ("artist", "Someone Else"),
            ("album", "Low Tide Radio"),
            ("date", "2019"),
            ("genre", "Indie Rock"),
        ])
    }

    #[test]
    fn readme_group_format_with_date() {
        assert_eq!(
            format(GROUP, &album()),
            "Northern Static – Low Tide Radio (2019)"
        );
    }

    #[test]
    fn readme_group_format_without_date() {
        let src = Src::new(&[
            ("album artist", "Northern Static"),
            ("album", "Low Tide Radio"),
        ]);
        assert_eq!(format(GROUP, &src), "Northern Static – Low Tide Radio");
    }

    #[test]
    fn blank_value_counts_as_missing() {
        let src = Src::new(&[
            ("album artist", "Northern Static"),
            ("album", "Low Tide Radio"),
            ("date", "   "),
        ]);
        assert_eq!(format(GROUP, &src), "Northern Static – Low Tide Radio");
    }

    #[test]
    fn album_artist_falls_back_to_artist() {
        let src = Src::new(&[("artist", "Mara Velden"), ("album", "Glass Orchard")]);
        assert_eq!(format(GROUP, &src), "Mara Velden – Glass Orchard");
        let blank = Src::new(&[("album artist", " "), ("artist", "Mara Velden")]);
        assert_eq!(format("%album artist%", &blank), "Mara Velden");
    }

    #[test]
    fn album_artist_preferred_over_artist() {
        assert_eq!(format("%album artist%", &album()), "Northern Static");
        assert_eq!(format("%artist%", &album()), "Someone Else");
    }

    #[test]
    fn fallback_only_applies_to_album_artist() {
        let src = Src::new(&[("artist", "Mara Velden")]);
        assert_eq!(format("[%album%]x", &src), "x");
        assert_eq!(format("[by %album artist%]", &src), "by Mara Velden");
        assert_eq!(format("[by %album artist%]", &Src::default()), "");
    }

    #[test]
    fn missing_field_outside_block_is_empty() {
        assert_eq!(format("a%nothing%b", &album()), "ab");
        assert_eq!(format("%nothing%", &Src::default()), "");
    }

    #[test]
    fn names_are_case_insensitive_and_trimmed() {
        assert_eq!(format("%ALBUM ARTIST%", &album()), "Northern Static");
        assert_eq!(format("% Album %|%Date%", &album()), "Low Tide Radio|2019");
        let src = album();
        let _ = format("%  GeNrE %", &src);
        assert_eq!(src.asked.borrow().as_slice(), ["genre"]);
    }

    #[test]
    fn double_percent_is_literal() {
        assert_eq!(format("100%%", &album()), "100%");
        assert_eq!(format("%%date%%", &album()), "%date%");
        assert_eq!(format("%date%%%", &album()), "2019%");
        assert_eq!(format("[%%]", &album()), "%");
    }

    #[test]
    fn unbalanced_percent_is_literal() {
        assert_eq!(format("50% off", &album()), "50% off");
        assert_eq!(format("%date", &album()), "%date");
        assert_eq!(format("%", &album()), "%");
        assert_eq!(format("% %", &album()), "% %");
        // A `%` cannot pair with one behind a bracket.
        assert_eq!(format("100% [%date%]", &album()), "100% 2019");
        assert_eq!(format("a%b\n%c", &album()), "a%b\n%c");
    }

    #[test]
    fn unbalanced_brackets_are_literal() {
        assert_eq!(format("[abc", &album()), "[abc");
        assert_eq!(format("abc]", &album()), "abc]");
        assert_eq!(format("]%date%[", &album()), "]2019[");
        assert_eq!(format("[%album artist%", &album()), "[Northern Static");
        assert_eq!(format("[[%date%]", &album()), "[2019");
        assert_eq!(format("[%date%]]", &album()), "2019]");
        // Even with a missing field the unclosed block is plain text.
        assert_eq!(format("[x %nothing% y", &album()), "[x  y");
    }

    #[test]
    fn block_without_fields_is_shown() {
        assert_eq!(format("[hello]", &Src::default()), "hello");
        assert_eq!(format("a[]b", &Src::default()), "ab");
        assert_eq!(format("[[ (x) ]]", &Src::default()), " (x) ");
    }

    #[test]
    fn block_requires_all_direct_fields() {
        let src = Src::new(&[("artist", "A"), ("title", "T")]);
        assert_eq!(format("[%artist% - %title%]", &src), "A - T");
        assert_eq!(format("[%artist% - %album%]", &src), "");
        assert_eq!(format("<[%album%]>", &src), "<>");
    }

    #[test]
    fn nested_blocks_decide_for_themselves() {
        let fmt = "%album%[ (%date%[, %genre%])]";
        assert_eq!(format(fmt, &album()), "Low Tide Radio (2019, Indie Rock)");
        let no_genre = Src::new(&[("album", "Low Tide Radio"), ("date", "2019")]);
        assert_eq!(format(fmt, &no_genre), "Low Tide Radio (2019)");
        let no_date = Src::new(&[("album", "Low Tide Radio"), ("genre", "Indie Rock")]);
        assert_eq!(format(fmt, &no_date), "Low Tide Radio");
        // An inner missing field does not hide the outer block.
        assert_eq!(
            format("[<%album%[%nothing%]>]", &album()),
            "<Low Tide Radio>"
        );
    }

    #[test]
    fn readme_layout_b_second_line() {
        let src = Src::new(&[("genre", "Indie Rock"), ("codec", "FLAC")]);
        assert_eq!(format("%genre% · %codec%", &src), "Indie Rock · FLAC");
    }

    #[test]
    fn unicode_text_survives() {
        let src = Src::new(&[("artist", "Ilse Corva"), ("title", "Çığ — Ünlü")]);
        assert_eq!(
            format("«%artist%» ‒ %title% ♪", &src),
            "«Ilse Corva» ‒ Çığ — Ünlü ♪"
        );
    }

    #[test]
    fn parse_once_eval_many() {
        let f = Format::parse(GROUP);
        assert_eq!(f.eval(&album()), "Northern Static – Low Tide Radio (2019)");
        let other = Src::new(&[("artist", "Halvard Trio"), ("album", "Winter Sessions")]);
        assert_eq!(f.eval(&other), "Halvard Trio – Winter Sessions");
        assert_eq!(Format::parse(""), Format::default());
        assert_eq!(Format::default().eval(&album()), "");
    }

    #[test]
    fn fields_lists_distinct_names_in_order() {
        let f = Format::parse("%Album Artist% – %album%[ (%date%)] %album% [%genre%[%date%]]");
        assert_eq!(
            f.fields(),
            ["album artist", "artist", "album", "date", "genre"]
        );
        let g = Format::parse("%artist% %album artist%");
        assert_eq!(g.fields(), ["artist", "album artist"]);
        assert!(Format::parse("no fields %% [x]").fields().is_empty());
        assert!(Format::parse("50% off").fields().is_empty());
    }

    #[test]
    fn lookups_use_lowercase_names() {
        let src = album();
        let _ = format("%DATE% %Track Number% %album ARTIST%", &src);
        assert_eq!(
            src.asked.borrow().as_slice(),
            ["date", "track number", "album artist"]
        );
    }

    #[test]
    fn never_panics_on_random_input() {
        // Deterministic xorshift over an alphabet of syntax-heavy pieces.
        let pieces = [
            "%",
            "[",
            "]",
            "%date%",
            "%album artist%",
            "%%",
            " ",
            "ı",
            "–",
            "\n",
            "x",
            "%a",
            "é",
        ];
        let src = album();
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..3000 {
            let mut s = String::new();
            let len = (state % 12) as usize;
            for _ in 0..len {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                s.push_str(pieces[(state % pieces.len() as u64) as usize]);
            }
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let f = Format::parse(&s);
            let _ = f.eval(&src);
            let _ = f.fields();
        }
    }

    #[test]
    fn literal_text_round_trips_when_no_syntax() {
        let s = "Plain text – with ünïcödé, (parens) and 'quotes'";
        assert_eq!(format(s, &Src::default()), s);
    }

    // ---- Faz 19: expressions, filters, conditionals ----

    fn track() -> Src {
        Src::new(&[
            ("album artist", "The Northern Static"),
            ("artist", "Mara Velden"),
            ("album", "Low Tide Radio"),
            ("title", "harbour lights"),
            ("date", "2019-05-04"),
            ("genre", "Indie Rock"),
            ("tracknumber", "3"),
            ("totaldiscs", "2"),
            ("discnumber", "1"),
            ("codec", "FLAC"),
        ])
    }

    #[test]
    fn expressions_insert_fields_and_fallbacks() {
        let t = track();
        assert_eq!(format("{artist}", &t), "Mara Velden");
        assert_eq!(format("{ ALBUM  artist }", &t), "The Northern Static");
        assert_eq!(format("{composer|artist}", &t), "Mara Velden");
        assert_eq!(format("{composer|conductor|\"Unknown\"}", &t), "Unknown");
        assert_eq!(format("{composer}", &t), "");
        assert_eq!(
            format("{\"a \\\"quoted\\\" \\\\ text\"}", &t),
            "a \"quoted\" \\ text"
        );
        assert_eq!(format("{42}", &t), "42");
        assert_eq!(format("{-1.5}", &t), "-1.5");
        // album artist still falls back to artist inside expressions.
        let no_aa = Src::new(&[("artist", "Mara Velden")]);
        assert_eq!(format("{album artist}", &no_aa), "Mara Velden");
    }

    #[test]
    fn filters_transform_values() {
        let t = track();
        let cases = [
            ("{title:upper}", "HARBOUR LIGHTS"),
            ("{album:lower}", "low tide radio"),
            ("{title:caps}", "Harbour Lights"),
            ("{tracknumber:pad(2)}", "03"),
            ("{tracknumber:pad(4, \"_\")}", "___3"),
            ("{tracknumber:pad}", "03"),
            ("{date:year}", "2019"),
            ("{\"20190504\":year}", "2019"),
            ("{\"May 19\":year}", ""),
            ("{date:left(7)}", "2019-05"),
            ("{date:right(2)}", "04"),
            ("{artist:first}", "M"),
            ("{album artist:initial}", "N"),
            ("{album artist:nothe}", "Northern Static"),
            ("{album artist:swapthe}", "Northern Static, The"),
            ("{\"Theremin\":swapthe}", "Theremin"),
            ("{genre:replace(\" \", \"-\")}", "Indie-Rock"),
            ("{codec:len}", "4"),
            ("{date:year:prefix(\"(\"):suffix(\")\")}", "(2019)"),
            ("{composer:default(\"n/a\")}", "n/a"),
            ("{\"  padded  \":trim}", "padded"),
            ("{\"03/12\":num}", "3"),
            ("{\"Disc 2\":num}", "2"),
            ("{\"000\":num}", "0"),
            ("{\"Çığ Ünlü Æsir\":ascii}", "Cig Unlu AEsir"),
            ("{\"AC/DC: Live?\":safe}", "AC_DC_ Live_"),
            ("{\"2Pac\":initial}", "#"),
            ("{title:upper:left(3)}", "HAR"),
            ("{title:UPPER}", "HARBOUR LIGHTS"),
        ];
        for (fmt, want) in cases {
            assert_eq!(format(fmt, &t), want, "{fmt}");
        }
    }

    #[test]
    fn text_adding_filters_keep_empty_values_empty() {
        let t = track();
        assert_eq!(format("[{composer:pad(2)}. ]x", &t), "x");
        assert_eq!(format("[{composer:prefix(\"by \")}]", &t), "");
        assert_eq!(format("{composer:suffix(\"!\")|\"none\"}", &t), "none");
        assert_eq!(format("[{tracknumber:pad(2)}. ]x", &t), "03. x");
    }

    #[test]
    fn expressions_take_part_in_optional_blocks() {
        let t = track();
        assert_eq!(
            format("{album}[ ({date:year})]", &t),
            "Low Tide Radio (2019)"
        );
        assert_eq!(format("{album}[ ({composer})]", &t), "Low Tide Radio");
        // A literal fallback is never empty, so the block shows.
        assert_eq!(format("[<{composer|\"?\"}>]", &t), "<?>");
    }

    #[test]
    fn conditionals_choose_branches() {
        let t = track();
        assert_eq!(
            format("{if totaldiscs > 1}CD{discnumber} {end}{title}", &t),
            "CD1 harbour lights"
        );
        let single = Src::new(&[("totaldiscs", "1"), ("title", "x")]);
        assert_eq!(format("{if totaldiscs > 1}CD {end}{title}", &single), "x");
        assert_eq!(format("{if composer}has{else}none{end}", &t), "none");
        assert_eq!(format("{IF NOT composer}none{END}", &t), "none");
        assert_eq!(
            format("{if !genre}no genre{else}{genre}{end}", &t),
            "Indie Rock"
        );
        assert_eq!(format("{if codec = \"flac\"}lossless{end}", &t), "lossless");
        assert_eq!(
            format("{if codec == \"FLAC\"}lossless{end}", &t),
            "lossless"
        );
        assert_eq!(format("{if codec != \"MP3\"}not mp3{end}", &t), "not mp3");
        // Bare words are fields.
        assert_eq!(
            format("{if album artist = artist}same{else}different{end}", &t),
            "different"
        );
        assert_eq!(format("{if date:year >= 2000}new{else}old{end}", &t), "new");
        assert_eq!(format("{if date:year < 1990}old{else}new{end}", &t), "new");
        assert_eq!(format("{if tracknumber <= 3}early{end}", &t), "early");
        // Numbers compare numerically, text case-insensitively.
        assert_eq!(format("{if \"10\" > \"9\"}num{end}", &t), "num");
        assert_eq!(format("{if \"b\" > \"A\"}text{end}", &t), "text");
        // An empty side equals only another empty side.
        assert_eq!(format("{if composer < 1990}old{else}?{end}", &t), "?");
        assert_eq!(format("{if composer >= 1990}new{else}?{end}", &t), "?");
        assert_eq!(format("{if composer != 1}differs{end}", &t), "differs");
        assert_eq!(
            format("{if composer = conductor}both empty{end}", &t),
            "both empty"
        );
        // Nested conditionals and blocks.
        assert_eq!(
            format("{if genre}[{genre}{if date} / {date:year}{end}]{end}", &t),
            "Indie Rock / 2019"
        );
        // A missing field inside a branch does not hide the enclosing block.
        assert_eq!(
            format("[{album}{if genre} {composer}{end}]", &t),
            "Low Tide Radio "
        );
        // But a missing field next to the conditional does.
        assert_eq!(format("[{composer}{if genre}x{end}]y", &t), "y");
    }

    #[test]
    fn malformed_braces_are_literal_and_reported() {
        let t = track();
        let (f, problems) = Format::parse_checked("{artist");
        assert_eq!(f.eval(&t), "{artist");
        assert_eq!(
            problems,
            [Problem {
                pos: 0,
                kind: ProblemKind::UnclosedBrace
            }]
        );
        assert_eq!(format("{}", &t), "{}");
        assert_eq!(format("{ }", &t), "{ }");
        assert_eq!(format("{if}", &t), "{if}");
        assert_eq!(format("{{artist}}", &t), "{artist}");
        assert_eq!(format("a}b", &t), "a}b");
        assert_eq!(format("{artist:(}", &t), "{artist:(}");
        assert_eq!(format("{artist:pad(2) x}", &t), "{artist:pad(2) x}");
        assert_eq!(format("{\"open}", &t), "{\"open}");
        let (f, problems) = Format::parse_checked("x {title:shout} y");
        assert_eq!(f.eval(&t), "x harbour lights y");
        assert_eq!(
            problems,
            [Problem {
                pos: 2,
                kind: ProblemKind::UnknownFilter("shout".into())
            }]
        );
        // A filter problem inside an expression that is not understood is only
        // reported once.
        let (f, problems) = Format::parse_checked("{title:shout:pad(2) x}");
        assert_eq!(f.eval(&t), "{title:shout:pad(2) x}");
        assert_eq!(
            problems,
            [Problem {
                pos: 0,
                kind: ProblemKind::BadExpression
            }]
        );
        let (f, problems) = Format::parse_checked("a{end}b{else}");
        assert_eq!(f.eval(&t), "a{end}b{else}");
        assert_eq!(problems.len(), 2);
        assert!(problems.iter().all(|p| p.kind == ProblemKind::StrayKeyword));
        let (f, problems) = Format::parse_checked("{if genre}a{else}b{else}c{end}");
        assert_eq!(f.eval(&t), "a");
        assert_eq!(
            problems,
            [Problem {
                pos: 18,
                kind: ProblemKind::StrayKeyword
            }]
        );
        let (f, problems) = Format::parse_checked("{if genre}yes");
        assert_eq!(f.eval(&t), "yes");
        assert_eq!(
            problems,
            [Problem {
                pos: 0,
                kind: ProblemKind::UnclosedIf
            }]
        );
        // An {if} opened in a block closes with the block.
        let (f, problems) = Format::parse_checked("[{if composer}a]b");
        assert_eq!(f.eval(&t), "b");
        assert_eq!(
            problems,
            [Problem {
                pos: 1,
                kind: ProblemKind::UnclosedIf
            }]
        );
        // A block opened in an {if} and still open at {end} is literal text.
        let (f, problems) = Format::parse_checked("{if genre}[x{end}]");
        assert_eq!(f.eval(&t), "[x]");
        assert_eq!(problems.len(), 2);
        let (_, problems) = Format::parse_checked("a]b[c");
        assert_eq!(problems.len(), 2);
        assert!(problems
            .iter()
            .all(|p| p.kind == ProblemKind::UnbalancedBracket));
        // A line break ends the search for `}`.
        assert_eq!(format("{artist\n}", &t), "{artist\n}");
        assert_eq!(Format::parse_checked(GROUP).1, []);
    }

    #[test]
    fn percent_fields_stop_at_braces() {
        let t = track();
        assert_eq!(format("100% {codec} 50%", &t), "100% FLAC 50%");
        assert_eq!(
            format("%artist% / {artist}", &t),
            "Mara Velden / Mara Velden"
        );
        assert_eq!(format("%album  artist%", &t), "The Northern Static");
    }

    #[test]
    fn fields_include_expressions_and_conditions() {
        let f = Format::parse(
            "{if totaldiscs > 1}{discnumber}{end}{composer|album artist:upper}[{date:year}]",
        );
        assert_eq!(
            f.fields(),
            [
                "totaldiscs",
                "discnumber",
                "composer",
                "album artist",
                "artist",
                "date"
            ]
        );
        let g = Format::parse("{if genre = \"Rock\"}{else}{codec}{end}");
        assert_eq!(g.fields(), ["genre", "codec"]);
    }

    #[test]
    fn safe_file_names() {
        assert_eq!(
            safe_file_name("  a/b\\c:d*e?f\"g<h>i|j  "),
            "a_b_c_d_e_f_g_h_i_j"
        );
        assert_eq!(safe_file_name("Trailing dots..."), "Trailing dots");
        assert_eq!(safe_file_name("CON"), "CON_");
        assert_eq!(safe_file_name("com3.txt"), "com3_.txt");
        assert_eq!(safe_file_name("COM10"), "COM10");
        assert_eq!(safe_file_name("Console"), "Console");
        assert_eq!(safe_file_name("tab\there"), "tab_here");
        assert_eq!(safe_file_name("..."), "");
        assert_eq!(ascii_fold("İstanbul Şarkıları Ğ"), "Istanbul Sarkilari G");
    }

    #[test]
    fn expressions_never_panic_on_random_input() {
        let pieces = [
            "{", "}", "|", ":", "(", ")", "\"", "\\", "if ", "else", "end", "not ", "!", "=", "<",
            ">", "artist", "date", "pad(2)", "year", "[", "]", "%", "ı", " ", ",", "x",
        ];
        let src = track();
        let mut state: u64 = 0x2545_F491_4F6C_DD1D;
        for _ in 0..5000 {
            let mut s = String::new();
            let len = (state % 16) as usize;
            for _ in 0..len {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                s.push_str(pieces[(state % pieces.len() as u64) as usize]);
            }
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let (f, _) = Format::parse_checked(&s);
            let _ = f.eval(&src);
            let _ = f.fields();
        }
    }
}

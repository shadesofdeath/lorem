//! Format-string engine for playlist group headers and columns (README §15,
//! §7.4/§7.5), e.g. `%album artist% – %album%[ (%date%)]`.
//!
//! Syntax:
//! - `%field%` inserts a field; names are case-insensitive and trimmed.
//!   `%album artist%` falls back to `%artist%` when empty.
//! - `[ ... ]` is an optional block, omitted when any field directly inside it
//!   is empty or missing. Nested blocks decide for themselves (a missing field
//!   in an inner block only drops the inner block); a block without fields is
//!   always shown.
//! - `%%` is a literal `%`. A `%` with no closing `%` before the next `[`, `]`
//!   or line break, and unbalanced `[` / `]`, are literal text.
//!
//! Values consisting only of whitespace count as empty.

/// Supplies field values to [`Format::eval`].
pub trait FieldSource {
    /// Value of `name` (lowercase, e.g. `"album artist"`, `"date"`), if any.
    fn field(&self, name: &str) -> Option<String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Node {
    Text(String),
    Field(String),
    Block(Vec<Node>),
}

/// A compiled format string; parse once, evaluate many times.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Format {
    nodes: Vec<Node>,
}

impl Format {
    /// Compiles `src`. Never fails: malformed syntax is kept as literal text.
    pub fn parse(src: &str) -> Format {
        let mut root: Vec<Node> = Vec::new();
        // Children of the currently open `[` blocks, innermost last.
        let mut open: Vec<Vec<Node>> = Vec::new();
        let mut rest = src;
        while let Some(c) = rest.chars().next() {
            let after = rest.get(c.len_utf8()..).unwrap_or_default();
            rest = after;
            match c {
                '%' => {
                    if let Some(r) = after.strip_prefix('%') {
                        push_text(current(&mut root, &mut open), "%");
                        rest = r;
                    } else if let Some(end) = field_end(after) {
                        let raw = after.get(..end).unwrap_or_default();
                        let name = raw.trim().to_lowercase();
                        let nodes = current(&mut root, &mut open);
                        if name.is_empty() {
                            // `% %` names nothing: keep it verbatim.
                            push_text(nodes, "%");
                            push_text(nodes, raw);
                            push_text(nodes, "%");
                        } else {
                            nodes.push(Node::Field(name));
                        }
                        rest = after.get(end + 1..).unwrap_or_default();
                    } else {
                        push_text(current(&mut root, &mut open), "%");
                    }
                }
                '[' => open.push(Vec::new()),
                ']' => match open.pop() {
                    Some(children) => current(&mut root, &mut open).push(Node::Block(children)),
                    None => push_text(&mut root, "]"),
                },
                _ => {
                    let mut buf = [0u8; 4];
                    push_text(current(&mut root, &mut open), c.encode_utf8(&mut buf));
                }
            }
        }
        // Unclosed `[`: the bracket becomes text and its contents join the parent.
        while let Some(children) = open.pop() {
            let parent = current(&mut root, &mut open);
            push_text(parent, "[");
            for node in children {
                push_node(parent, node);
            }
        }
        Format { nodes: root }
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

/// The node list new content goes into: the innermost open block, else the root.
fn current<'a>(root: &'a mut Vec<Node>, open: &'a mut [Vec<Node>]) -> &'a mut Vec<Node> {
    match open.last_mut() {
        Some(top) => top,
        None => root,
    }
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
/// bracket or line break comes first.
fn field_end(s: &str) -> Option<usize> {
    for (i, c) in s.char_indices() {
        match c {
            '%' => return Some(i),
            '[' | ']' | '\r' | '\n' => return None,
            _ => {}
        }
    }
    None
}

/// Appends the evaluation of `nodes` to `out`; returns `false` when a field
/// directly in `nodes` was empty (nested blocks do not count).
fn eval_nodes(nodes: &[Node], src: &dyn FieldSource, out: &mut String) -> bool {
    let mut complete = true;
    for node in nodes {
        match node {
            Node::Text(t) => out.push_str(t),
            Node::Field(name) => match lookup(src, name) {
                Some(v) => out.push_str(&v),
                None => complete = false,
            },
            Node::Block(children) => {
                let mut inner = String::new();
                if eval_nodes(children, src, &mut inner) {
                    out.push_str(&inner);
                }
            }
        }
    }
    complete
}

/// Non-blank value of `name`; `album artist` falls back to `artist`.
fn lookup(src: &dyn FieldSource, name: &str) -> Option<String> {
    let value = src.field(name).filter(|v| !v.trim().is_empty());
    if value.is_none() && name == "album artist" {
        return src.field("artist").filter(|v| !v.trim().is_empty());
    }
    value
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
            Node::Block(children) => collect_fields(children, out),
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
}

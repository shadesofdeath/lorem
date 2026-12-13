//! "Format from file name" (README §11): extracts tag values from a file name
//! or path with a pattern such as `%tracknumber% - %title%` or
//! `%artist%\%album%\%tracknumber%. %title%`.
//!
//! Fields: `%artist%` `%title%` `%album%` `%tracknumber%` `%date%` `%genre%`
//! `%album artist%` `%discnumber%`, plus `%_%` (matched, then ignored); names
//! are case-insensitive. `%%` is a literal `%`. Fields must be separated by
//! literal text. Matching goes left to right: every field takes the shortest
//! text after which the rest of the pattern can still match (the last field
//! takes the rest). Literals match ASCII case-insensitively, values are
//! trimmed and must not be empty (except `%_%`), and track/disc numbers must
//! be digits (`3/12` yields `3`; leading zeros are kept).
//!
//! A pattern containing `\` or `/` is matched against as many trailing path
//! components of the input; otherwise only the file name is used. In the
//! input, `\` always separates components and `/` does too when the pattern
//! has directories or the input looks like a path (it contains `\` or starts
//! with a drive or `//`); in a bare name such as `3/12 - Song` it is text.
//! The extension of the last component is removed when it looks like one
//! (1–4 ASCII letters/digits with at least one letter), so pass the file name
//! or path rather than a bare stem that contains such a dot.

use crate::t;
use std::fmt;

/// Why a pattern was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatternError {
    /// The pattern is empty.
    Empty,
    /// The pattern has no field other than `%_%`.
    NoFields,
    /// A `%` has no closing `%`.
    Unterminated,
    /// `%name%` is not a supported field.
    UnknownField(String),
    /// Two fields follow each other without a literal separator.
    AdjacentFields,
}

/// The message in the interface language (§18; the `%field%` syntax stays).
impl fmt::Display for PatternError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PatternError::Empty => f.write_str(t!("pattern.empty")),
            PatternError::NoFields => f.write_str(t!("pattern.no_fields")),
            PatternError::Unterminated => f.write_str(t!("pattern.unterminated")),
            PatternError::UnknownField(name) => {
                f.write_str(&t!("pattern.unknown_field", name = name))
            }
            PatternError::AdjacentFields => f.write_str(t!("pattern.adjacent_fields")),
        }
    }
}

impl std::error::Error for PatternError {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Lit(String),
    /// Canonical field name; `None` for `%_%`.
    Field(Option<&'static str>),
}

/// A compiled file-name pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    toks: Vec<Tok>,
    /// Number of directory separators in the pattern.
    dirs: usize,
}

/// Upper bound on matcher steps, so pathological patterns cannot hang the UI.
const MATCH_BUDGET: u32 = 100_000;

/// Compiles a pattern; `/` and `\` are equivalent, surrounding whitespace and
/// leading separators are ignored.
pub fn parse_pattern(pattern: &str) -> Result<Pattern, PatternError> {
    let normalized = pattern.trim().replace('/', "\\");
    let body = normalized.trim_start_matches('\\');
    if body.trim().is_empty() {
        return Err(PatternError::Empty);
    }
    let mut toks: Vec<Tok> = Vec::new();
    let mut rest = body;
    while let Some(c) = rest.chars().next() {
        let after = rest.get(c.len_utf8()..).unwrap_or_default();
        if c != '%' {
            push_lit(&mut toks, c);
            rest = after;
            continue;
        }
        if let Some(r) = after.strip_prefix('%') {
            push_lit(&mut toks, '%');
            rest = r;
            continue;
        }
        let end = after.find('%').ok_or(PatternError::Unterminated)?;
        let name = after.get(..end).unwrap_or_default();
        let field = canonical_field(name)
            .ok_or_else(|| PatternError::UnknownField(name.trim().to_string()))?;
        if matches!(toks.last(), Some(Tok::Field(_))) {
            return Err(PatternError::AdjacentFields);
        }
        toks.push(Tok::Field(field));
        rest = after.get(end + 1..).unwrap_or_default();
    }
    if !toks.iter().any(|t| matches!(t, Tok::Field(Some(_)))) {
        return Err(PatternError::NoFields);
    }
    let dirs = toks
        .iter()
        .map(|t| match t {
            Tok::Lit(l) => l.matches('\\').count(),
            Tok::Field(_) => 0,
        })
        .sum();
    Ok(Pattern { toks, dirs })
}

impl Pattern {
    /// Matches `path_or_stem` and returns `(field, value)` pairs in the order
    /// of [`Pattern::fields`] (a field used twice reports its first match), or
    /// `None` when the input does not fit the pattern.
    pub fn apply(&self, path_or_stem: &str) -> Option<Vec<(String, String)>> {
        let subject = self.subject(path_or_stem)?;
        let mut caps = Vec::new();
        let mut budget = MATCH_BUDGET;
        if !match_from(&self.toks, &subject, 0, &mut caps, &mut budget) {
            return None;
        }
        let mut out: Vec<(String, String)> = Vec::new();
        for (name, value) in caps {
            if !out.iter().any(|(n, _)| n == name) {
                out.push((name.to_string(), value));
            }
        }
        Some(out)
    }

    /// Distinct field names set by the pattern (canonical, lowercase, without
    /// `%_%`), in order of first appearance.
    pub fn fields(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for tok in &self.toks {
            if let Tok::Field(Some(name)) = tok {
                if !out.iter().any(|n| n == name) {
                    out.push((*name).to_string());
                }
            }
        }
        out
    }

    /// The text the pattern is matched against: the last `dirs + 1` path
    /// components joined with `\`, with the extension removed.
    fn subject(&self, input: &str) -> Option<String> {
        let comps = path_components(input, self.dirs > 0 || looks_like_path(input));
        let (last, dirs) = comps.split_last()?;
        let skip = dirs.len().checked_sub(self.dirs)?;
        let mut parts: Vec<&str> = dirs.iter().skip(skip).map(String::as_str).collect();
        parts.push(strip_extension(last));
        Some(parts.join("\\"))
    }
}

fn push_lit(toks: &mut Vec<Tok>, c: char) {
    if let Some(Tok::Lit(last)) = toks.last_mut() {
        last.push(c);
    } else {
        toks.push(Tok::Lit(c.to_string()));
    }
}

/// `Some(None)` for `%_%`, `Some(Some(name))` for a known field, `None` otherwise.
fn canonical_field(raw: &str) -> Option<Option<&'static str>> {
    let name = raw.trim().to_ascii_lowercase();
    let canonical = match name.as_str() {
        "_" => return Some(None),
        "artist" => "artist",
        "title" => "title",
        "album" => "album",
        "tracknumber" | "track number" | "track" => "tracknumber",
        "date" | "year" => "date",
        "genre" => "genre",
        "album artist" | "albumartist" => "album artist",
        "discnumber" | "disc number" | "disc" => "discnumber",
        _ => return None,
    };
    Some(Some(canonical))
}

/// Whether `/` in `input` is a path separator: true when the input also has
/// `\` or starts with a drive or `//`. A bare name keeps it, so "3/12 - x"
/// stays one component.
fn looks_like_path(input: &str) -> bool {
    let s = input.trim();
    s.contains('\\') || s.starts_with("//") || s.get(..2).is_some_and(is_drive)
}

/// Path components without drive or UNC prefix; `/` separates too when
/// `slash_separates`.
fn path_components(input: &str, slash_separates: bool) -> Vec<String> {
    let s = if slash_separates {
        input.trim().replace('/', "\\")
    } else {
        input.trim().to_string()
    };
    let mut rest = s.as_str();
    let mut skip = 0;
    if let Some(r) = rest.strip_prefix("\\\\?\\") {
        rest = r;
        if let Some(r) = strip_prefix_ci(rest, "UNC\\") {
            rest = r;
            skip = 2;
        }
    } else if let Some(r) = rest.strip_prefix("\\\\") {
        // \\server\share
        rest = r;
        skip = 2;
    }
    let mut comps = rest
        .split('\\')
        .filter(|c| !c.is_empty())
        .skip(skip)
        .peekable();
    // `C:` is a drive, not a component.
    let _drive = comps.next_if(|c| is_drive(c));
    comps.map(str::to_string).collect()
}

fn is_drive(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 2 && b.first().is_some_and(u8::is_ascii_alphabetic) && b.get(1) == Some(&b':')
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        s.get(prefix.len()..)
    } else {
        None
    }
}

/// Removes a trailing `.ext` of 1–4 ASCII alphanumerics containing a letter.
fn strip_extension(name: &str) -> &str {
    let Some(dot) = name.rfind('.').filter(|&d| d > 0) else {
        return name;
    };
    let ext = name.get(dot + 1..).unwrap_or_default();
    let is_ext = (1..=4).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && ext.bytes().any(|b| b.is_ascii_alphabetic());
    if is_ext {
        name.get(..dot).unwrap_or(name)
    } else {
        name
    }
}

/// Backtracking matcher: tries every field end (shortest first) and keeps the
/// first assignment that matches the whole subject.
fn match_from(
    toks: &[Tok],
    s: &str,
    pos: usize,
    caps: &mut Vec<(&'static str, String)>,
    budget: &mut u32,
) -> bool {
    if *budget == 0 {
        return false;
    }
    *budget -= 1;
    let Some((first, rest)) = toks.split_first() else {
        return pos == s.len();
    };
    let Some(tail) = s.get(pos..) else {
        return false;
    };
    match first {
        Tok::Lit(lit) => {
            starts_with_ci(tail, lit) && match_from(rest, s, pos + lit.len(), caps, budget)
        }
        &Tok::Field(field) => match rest.first() {
            None => match field_value(field, tail) {
                Some(value) => {
                    if let Some(name) = field {
                        caps.push((name, value));
                    }
                    true
                }
                None => false,
            },
            Some(Tok::Lit(lit)) => {
                let mut from = 0;
                while let Some(off) = find_ci(tail, lit, from) {
                    if *budget == 0 {
                        return false;
                    }
                    let candidate = tail.get(..off).unwrap_or_default();
                    if let Some(value) = field_value(field, candidate) {
                        let mark = caps.len();
                        if let Some(name) = field {
                            caps.push((name, value));
                        }
                        if match_from(rest, s, pos + off, caps, budget) {
                            return true;
                        }
                        caps.truncate(mark);
                    }
                    from = off + 1;
                }
                false
            }
            // Adjacent fields are rejected by `parse_pattern`.
            Some(Tok::Field(_)) => false,
        },
    }
}

/// Validated, trimmed value of a field candidate.
fn field_value(field: Option<&str>, raw: &str) -> Option<String> {
    let v = raw.trim();
    match field {
        None => Some(String::new()),
        Some("tracknumber" | "discnumber") => number_value(v),
        Some(_) if v.is_empty() => None,
        Some(_) => Some(v.to_string()),
    }
}

/// `"3"`, `"03"`, `"3/12"`, `"3 / 12"` → the number before the slash.
fn number_value(v: &str) -> Option<String> {
    let is_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (num, total) = match v.split_once('/') {
        Some((n, t)) => (n.trim(), Some(t.trim())),
        None => (v, None),
    };
    if !is_digits(num) || total.is_some_and(|t| !is_digits(t)) {
        return None;
    }
    Some(num.to_string())
}

fn starts_with_ci(hay: &str, needle: &str) -> bool {
    hay.as_bytes()
        .get(..needle.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(needle.as_bytes()))
}

/// First byte offset `>= from` where `needle` occurs (ASCII case-insensitive).
fn find_ci(hay: &str, needle: &str, from: usize) -> Option<usize> {
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    let last = h.len().checked_sub(n.len())?;
    (from..=last).find(|&i| {
        hay.is_char_boundary(i)
            && h.get(i..i + n.len())
                .is_some_and(|w| w.eq_ignore_ascii_case(n))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn apply(pattern: &str, input: &str) -> Option<Vec<(String, String)>> {
        parse_pattern(pattern).unwrap().apply(input)
    }

    #[test]
    fn readme_track_title() {
        let p = parse_pattern("%tracknumber% - %title%").unwrap();
        assert_eq!(
            p.apply("03 - Paper Boats.flac"),
            Some(pairs(&[("tracknumber", "03"), ("title", "Paper Boats")]))
        );
        assert_eq!(p.fields(), ["tracknumber", "title"]);
    }

    #[test]
    fn file_name_pattern_uses_last_component_of_path() {
        let expected = Some(pairs(&[("tracknumber", "03"), ("title", "Paper Boats")]));
        assert_eq!(
            apply(
                "%tracknumber% - %title%",
                r"C:\Music\Northern Static\Low Tide Radio\03 - Paper Boats.flac"
            ),
            expected
        );
        assert_eq!(
            apply("%tracknumber% - %title%", "D:/Music/03 - Paper Boats.flac"),
            expected
        );
        assert_eq!(
            apply("%tracknumber% - %title%", "03 - Paper Boats"),
            expected
        );
    }

    #[test]
    fn readme_directory_pattern() {
        let p = parse_pattern(r"%artist%\%album%\%tracknumber%. %title%").unwrap();
        assert_eq!(
            p.apply(r"C:\Music\Northern Static\Low Tide Radio\03. Paper Boats.flac"),
            Some(pairs(&[
                ("artist", "Northern Static"),
                ("album", "Low Tide Radio"),
                ("tracknumber", "03"),
                ("title", "Paper Boats"),
            ]))
        );
        assert_eq!(p.fields(), ["artist", "album", "tracknumber", "title"]);
        // Relative input with exactly enough components.
        assert!(p
            .apply(r"Northern Static\Low Tide Radio\03. Paper Boats.flac")
            .is_some());
    }

    #[test]
    fn forward_slashes_in_pattern_and_input() {
        let p = parse_pattern("%artist%/%album%/%tracknumber% %title%").unwrap();
        let got = p.apply("C:/Music/Mara Velden/Glass Orchard/01 Cold Fruit.flac");
        assert_eq!(
            got,
            Some(pairs(&[
                ("artist", "Mara Velden"),
                ("album", "Glass Orchard"),
                ("tracknumber", "01"),
                ("title", "Cold Fruit"),
            ]))
        );
    }

    #[test]
    fn directory_pattern_needs_enough_components() {
        let p = parse_pattern(r"%artist%\%album%\%title%").unwrap();
        assert_eq!(p.apply(r"Low Tide Radio\Paper Boats.flac"), None);
        assert_eq!(p.apply(r"C:\Album\Paper Boats.flac"), None);
        assert_eq!(p.apply("Paper Boats.flac"), None);
        assert_eq!(p.apply(""), None);
    }

    #[test]
    fn drive_and_unc_prefixes_are_not_components() {
        let p = parse_pattern(r"%album%\%title%").unwrap();
        assert_eq!(p.apply(r"C:\Paper Boats.flac"), None);
        assert_eq!(
            p.apply(r"\\nas\music\Low Tide Radio\Paper Boats.flac"),
            Some(pairs(&[
                ("album", "Low Tide Radio"),
                ("title", "Paper Boats")
            ]))
        );
        assert_eq!(p.apply(r"\\nas\music\Paper Boats.flac"), None);
        assert_eq!(
            p.apply(r"\\?\C:\Low Tide Radio\Paper Boats.flac"),
            Some(pairs(&[
                ("album", "Low Tide Radio"),
                ("title", "Paper Boats")
            ]))
        );
        assert_eq!(p.apply(r"\\?\UNC\nas\music\Paper Boats.flac"), None);
    }

    #[test]
    fn no_match_returns_none() {
        assert_eq!(apply("%tracknumber% - %title%", "Paper Boats.flac"), None);
        assert_eq!(apply("%artist% - %title%", "Northern Static.flac"), None);
        assert_eq!(apply("%artist% - %title%", " - Paper Boats.flac"), None);
        assert_eq!(apply("%artist% - %title%", "Northern Static - .flac"), None);
    }

    #[test]
    fn fields_match_lazily_and_last_takes_rest() {
        assert_eq!(
            apply(
                "%artist% - %title%",
                "Northern Static - Paper Boats - Live.mp3"
            ),
            Some(pairs(&[
                ("artist", "Northern Static"),
                ("title", "Paper Boats - Live")
            ]))
        );
    }

    #[test]
    fn backtracks_when_number_check_fails() {
        assert_eq!(
            apply(
                "%artist% - %tracknumber% - %title%",
                "Kestrel - Vane - 03 - Field Recordings.flac"
            ),
            Some(pairs(&[
                ("artist", "Kestrel - Vane"),
                ("tracknumber", "03"),
                ("title", "Field Recordings"),
            ]))
        );
    }

    #[test]
    fn track_numbers_must_be_digits() {
        assert_eq!(apply("%tracknumber% - %title%", "A3 - Song.flac"), None);
        assert_eq!(
            apply("%tracknumber% - %title%", "3/12 - Song.flac"),
            Some(pairs(&[("tracknumber", "3"), ("title", "Song")]))
        );
        assert_eq!(
            apply("%tracknumber%_%title%", "3 / 12_Song.flac"),
            Some(pairs(&[("tracknumber", "3"), ("title", "Song")]))
        );
        assert_eq!(apply("%tracknumber% - %title%", "3/ - Song.flac"), None);
        assert_eq!(apply("%tracknumber% - %title%", "/12 - Song.flac"), None);
        assert_eq!(apply("%tracknumber% - %title%", "٣ - Song.flac"), None);
    }

    #[test]
    fn disc_number_and_case_insensitive_literals() {
        let p = parse_pattern(r"CD%discnumber%\%tracknumber% %title%").unwrap();
        assert_eq!(
            p.apply(r"C:\Album\cd2\05 Woodsmoke.flac"),
            Some(pairs(&[
                ("discnumber", "2"),
                ("tracknumber", "05"),
                ("title", "Woodsmoke")
            ]))
        );
        assert_eq!(p.apply(r"C:\Album\Disc 2\05 Woodsmoke.flac"), None);
    }

    #[test]
    fn values_are_trimmed() {
        assert_eq!(
            apply("%tracknumber%.%title%", "03.   Paper Boats  .flac"),
            Some(pairs(&[("tracknumber", "03"), ("title", "Paper Boats")]))
        );
    }

    #[test]
    fn leading_and_trailing_literals() {
        assert_eq!(
            apply("(%date%) %album%", "(2019) Low Tide Radio"),
            Some(pairs(&[("date", "2019"), ("album", "Low Tide Radio")]))
        );
        assert_eq!(
            apply(
                "%artist% - %title% (live)",
                "Halvard Trio - Lantern (Live).flac"
            ),
            Some(pairs(&[("artist", "Halvard Trio"), ("title", "Lantern")]))
        );
        assert_eq!(
            apply("%artist% - %title% (live)", "Halvard Trio - Lantern.flac"),
            None
        );
    }

    #[test]
    fn ignore_field() {
        let p = parse_pattern("%_% - %tracknumber% - %title%").unwrap();
        assert_eq!(
            p.apply("Low Tide Radio - 03 - Paper Boats.flac"),
            Some(pairs(&[("tracknumber", "03"), ("title", "Paper Boats")]))
        );
        assert_eq!(p.fields(), ["tracknumber", "title"]);
        // `%_%` may be empty.
        assert!(apply("%_%[%title%]", "[Paper Boats]").is_some());
    }

    #[test]
    fn repeated_field_reports_first_match() {
        let p = parse_pattern(r"%artist%\%artist% - %title%").unwrap();
        assert_eq!(p.fields(), ["artist", "title"]);
        assert_eq!(
            p.apply(r"Various\Aster Lane - Porch Light.flac"),
            Some(pairs(&[("artist", "Various"), ("title", "Porch Light")]))
        );
    }

    #[test]
    fn field_names_and_aliases() {
        let p = parse_pattern("%Album Artist% - %YEAR% - %Disc%.%track% %GENRE%").unwrap();
        assert_eq!(
            p.fields(),
            ["album artist", "date", "discnumber", "tracknumber", "genre"]
        );
        assert_eq!(
            p.apply("Sela Moor - 2015 - 1.07 Folk.flac"),
            Some(pairs(&[
                ("album artist", "Sela Moor"),
                ("date", "2015"),
                ("discnumber", "1"),
                ("tracknumber", "07"),
                ("genre", "Folk"),
            ]))
        );
        assert!(parse_pattern("%albumartist% - %title%").is_ok());
    }

    #[test]
    fn literal_percent() {
        assert_eq!(
            apply("%title% 100%%", "Static Bloom 100%.flac"),
            Some(pairs(&[("title", "Static Bloom")]))
        );
    }

    #[test]
    fn extension_handling() {
        let p = parse_pattern("%tracknumber% - %title%").unwrap();
        let title = |input: &str| {
            p.apply(input)
                .and_then(|v| v.into_iter().find(|(k, _)| k == "title"))
                .map(|(_, v)| v)
        };
        assert_eq!(
            title("03 - Mr. Brightside").as_deref(),
            Some("Mr. Brightside")
        );
        assert_eq!(
            title("03 - Mr. Brightside.mp3").as_deref(),
            Some("Mr. Brightside")
        );
        assert_eq!(title("03 - Track No.5").as_deref(), Some("Track No.5"));
        assert_eq!(title("03 - Opus.opus").as_deref(), Some("Opus"));
        assert_eq!(title("03 - Song.m4a").as_deref(), Some("Song"));
        assert_eq!(title("03 - .hidden").as_deref(), Some(".hidden"));
    }

    #[test]
    fn unicode_values_and_separators() {
        assert_eq!(
            apply(
                "%artist% – %title%",
                r"C:\Müzik\Mara Velden – Çiçek Bahçesi.flac"
            ),
            Some(pairs(&[
                ("artist", "Mara Velden"),
                ("title", "Çiçek Bahçesi")
            ]))
        );
        assert_eq!(
            apply("%artist%·%title%", "Ilse Corva·Apogee"),
            Some(pairs(&[("artist", "Ilse Corva"), ("title", "Apogee")]))
        );
    }

    #[test]
    fn pattern_whitespace_and_leading_separator() {
        let p = parse_pattern("  \\%album%\\%title%  ").unwrap();
        assert_eq!(
            p.apply(r"C:\Glass Orchard\Frost Line.flac"),
            Some(pairs(&[
                ("album", "Glass Orchard"),
                ("title", "Frost Line")
            ]))
        );
    }

    #[test]
    fn pattern_errors() {
        assert_eq!(parse_pattern(""), Err(PatternError::Empty));
        assert_eq!(parse_pattern("   "), Err(PatternError::Empty));
        assert_eq!(parse_pattern("\\"), Err(PatternError::Empty));
        assert_eq!(parse_pattern("just text"), Err(PatternError::NoFields));
        assert_eq!(parse_pattern("%_% - %_%"), Err(PatternError::NoFields));
        assert_eq!(parse_pattern("100%%"), Err(PatternError::NoFields));
        assert_eq!(parse_pattern("%title"), Err(PatternError::Unterminated));
        assert_eq!(
            parse_pattern("%artist% - %title"),
            Err(PatternError::Unterminated)
        );
        assert_eq!(
            parse_pattern("%artist% - %bpm%"),
            Err(PatternError::UnknownField("bpm".into()))
        );
        assert_eq!(parse_pattern("%% %%"), Err(PatternError::NoFields));
        assert_eq!(
            parse_pattern("%artist%%title%"),
            Err(PatternError::AdjacentFields)
        );
        assert_eq!(
            parse_pattern("%_%%title%"),
            Err(PatternError::AdjacentFields)
        );
        assert_eq!(
            PatternError::UnknownField("bpm".into()).to_string(),
            "unknown field %bpm%"
        );
        let boxed: Box<dyn std::error::Error> = Box::new(PatternError::Empty);
        assert_eq!(boxed.to_string(), "the pattern is empty");
        // Turkish (§18): the field syntax stays.
        use crate::i18n::{format, text_in, Lang};
        assert_eq!(
            format(
                text_in(Lang::Tr, "pattern.unknown_field"),
                &[("name", &"bpm")]
            ),
            "bilinmeyen alan %bpm%"
        );
        assert_eq!(text_in(Lang::Tr, "pattern.empty"), "desen boş");
    }

    #[test]
    fn pathological_input_terminates() {
        let pattern = "%artist% - %album% - %date% - %genre% - %title% - %tracknumber%";
        let p = parse_pattern(pattern).unwrap();
        let input = " - ".repeat(400) + "x";
        assert_eq!(p.apply(&input), None);
        let long = "a - ".repeat(300) + "07";
        let got = p.apply(&long).unwrap();
        assert_eq!(
            got.last().unwrap(),
            &("tracknumber".to_string(), "07".to_string())
        );
    }
}

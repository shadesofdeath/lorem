//! Text keys for the library-wide checks: two spellings of the same name give the same
//! key.
//!
//! * [`text_key`]: case folded with [`crate::util::text::fold`] (Turkish `İ`/`I`/`ı`/`i`
//!   all alike), diacritics removed (`é` → `e`, `ş` → `s`, `ß` → `ss`, `æ` → `ae`), `&`
//!   read as "and", and everything but letters and digits dropped, so spacing and
//!   punctuation never matter ("AC/DC" = "ACDC", "Don't" = "Dont").
//! * [`title_key`] also understands the parts of a title besides its name: groups in
//!   brackets and a trailing part after a spaced dash (` - `, ` – `, ` — `). Groups that
//!   only say the recording was remastered or repackaged ("(Remastered 2011)",
//!   "- 2011 Remaster", "[Deluxe Edition]", "(Album Version)", "(Original Mix)") are
//!   dropped, so those tracks key like the plain title. Version groups ("(Live)",
//!   "(Remix)", "(Acoustic Version)", "(Demo)", "(Instrumental)", "(Radio Edit)", …)
//!   stay part of the key, without filler and remaster words ("(Live Version)" =
//!   "(Live)"), unless versions are ignored. Other groups ("(Part 2)", "(Don't Fear)")
//!   stay in place. A "featuring" part ("feat. X", "ft. X", "featuring X", in brackets
//!   or not, and "(with X)") can be left out.
//! * [`artist_key`]: like [`text_key`], with a leading "The" or a trailing ", The"
//!   dropped and the featuring part optionally left out.
//! * [`album_key`]: like [`title_key`] with versions kept and featuring parts kept.

use crate::util::text::fold;

/// Words that introduce a featured artist (`with` only as the first word of a group).
const FEATURING: [&str; 3] = ["featuring", "feat", "ft"];

/// Spaced dashes that start a trailing title part.
const DASHES: [&str; 3] = [" - ", " \u{2013} ", " \u{2014} "];

/// Words of a group that marks a version of its own.
const VERSION_WORDS: [&str; 27] = [
    "live",
    "remix",
    "rmx",
    "acoustic",
    "demo",
    "instrumental",
    "unplugged",
    "karaoke",
    "acapella",
    "cappella",
    "reprise",
    "edit",
    "dub",
    "session",
    "sessions",
    "rehearsal",
    "alternate",
    "outtake",
    "take",
    "extended",
    "radio",
    "club",
    "orchestral",
    "piano",
    "symphonic",
    "cover",
    "remixed",
];

/// Words of a group that only says the recording was remastered or repackaged.
const SAME_SONG_WORDS: [&str; 10] = [
    "remaster",
    "remastered",
    "remastering",
    "remasterizado",
    "remasterizada",
    "remasterise",
    "remasterisee",
    "deluxe",
    "bonus",
    "explicit",
];

/// Two-word phrases with the same meaning.
const SAME_SONG_PHRASES: [(&str, &str); 4] = [
    ("album", "version"),
    ("lp", "version"),
    ("original", "mix"),
    ("original", "version"),
];

/// Words a version group may add without changing what it says.
const FILLER_WORDS: [&str; 4] = ["version", "edition", "track", "recording"];

/// Comparison key of free text (see the module documentation).
pub fn text_key(s: &str) -> String {
    let mut key = String::with_capacity(s.len());
    for c in fold(s).chars() {
        push_base(c, &mut key);
    }
    key
}

/// Appends what `c` (lowercase) contributes to a key: its base letters for a Latin
/// letter with diacritics or a ligature, "and" for `&`, the character itself for any
/// other letter or digit, nothing for punctuation, spaces and combining marks.
fn push_base(c: char, out: &mut String) {
    let base = match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ǎ' | 'ǻ' => "a",
        '\u{1EA0}'..='\u{1EB7}' => "a",
        'æ' | 'ǽ' => "ae",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' | 'đ' | 'ð' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        '\u{1EB8}'..='\u{1EC7}' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' | 'ħ' => "h",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | 'ǐ' => "i",
        '\u{1EC8}'..='\u{1ECB}' => "i",
        'ĳ' => "ij",
        'ĵ' => "j",
        'ķ' | 'ĸ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' | 'ŉ' | 'ŋ' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ơ' | 'ǒ' | 'ǿ' => "o",
        '\u{1ECC}'..='\u{1EE3}' => "o",
        'œ' => "oe",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' | 'ſ' => "s",
        'ß' => "ss",
        'ţ' | 'ť' | 'ŧ' | 'ț' => "t",
        'þ' => "th",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ư' | 'ǔ' | 'ǖ' | 'ǘ' | 'ǚ'
        | 'ǜ' => "u",
        '\u{1EE4}'..='\u{1EF1}' => "u",
        'ŵ' => "w",
        'ý' | 'ÿ' | 'ŷ' => "y",
        '\u{1EF2}'..='\u{1EF9}' => "y",
        'ź' | 'ż' | 'ž' => "z",
        '&' => "and",
        c if c.is_alphanumeric() => {
            out.push(c);
            return;
        }
        _ => return,
    };
    out.push_str(base);
}

/// The words of `s` (folded; split at anything but letters, digits and `&`), each as
/// its key.
fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric() && c != '&')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut key = String::with_capacity(w.len());
            w.chars().for_each(|c| push_base(c, &mut key));
            key
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// Whether `rest` starts with a "featuring" marker word ("feat", "feat.", "ft", …).
fn starts_featuring(rest: &str) -> bool {
    FEATURING.iter().any(|m| {
        rest.strip_prefix(m).is_some_and(|after| {
            after
                .chars()
                .next()
                .is_none_or(|c| c == '.' || c.is_whitespace())
        })
    })
}

/// `text` up to a "featuring" marker that follows a space ("a feat. b" → "a "); at the
/// very start of a name a marker is part of it ("Ft. Lauderdale").
fn before_featuring(text: &str, at_start: bool) -> &str {
    let mut prev_space = !at_start;
    for (i, c) in text.char_indices() {
        if prev_space && starts_featuring(&text[i..]) {
            return &text[..i];
        }
        prev_space = c.is_whitespace();
    }
    text
}

/// What a bracketed (or trailing) part of a title says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    Featuring,
    SameSong,
    Version,
    Other,
}

fn classify(words: &[String]) -> Group {
    let first = words.first().map(String::as_str);
    if first.is_some_and(|w| w == "with" || FEATURING.contains(&w)) {
        return Group::Featuring;
    }
    let version = words.iter().enumerate().any(|(i, w)| {
        VERSION_WORDS.contains(&w.as_str())
            || (w == "mix" && (i == 0 || words[i - 1] != "original"))
    });
    if version {
        return Group::Version;
    }
    let same = words.iter().any(|w| SAME_SONG_WORDS.contains(&w.as_str()))
        || words
            .windows(2)
            .any(|p| SAME_SONG_PHRASES.contains(&(p[0].as_str(), p[1].as_str())));
    if same {
        Group::SameSong
    } else {
        Group::Other
    }
}

/// One part of a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part<'a> {
    /// Text outside brackets.
    Text(&'a str),
    /// The inside of a bracket pair (nested brackets included), or everything after a
    /// spaced dash.
    Group(&'a str),
}

/// Splits a folded name into its parts, in order; `dash` makes a spaced dash outside
/// brackets start a last group.
fn split_parts(s: &str, dash: bool) -> Vec<Part<'_>> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        match c {
            '(' | '[' | '{' => {
                if depth == 0 {
                    parts.push(Part::Text(&s[start..i]));
                    start = i + 1;
                }
                depth += 1;
            }
            ')' | ']' | '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    parts.push(Part::Group(&s[start..i]));
                    start = i + 1;
                }
            }
            ' ' if depth == 0 && dash => {
                if let Some(d) = DASHES.iter().find(|d| s[i..].starts_with(*d)) {
                    parts.push(Part::Text(&s[start..i]));
                    parts.push(Part::Group(&s[i + d.len()..]));
                    return parts;
                }
            }
            _ => {}
        }
    }
    let rest = &s[start..];
    parts.push(if depth > 0 {
        Part::Group(rest)
    } else {
        Part::Text(rest)
    });
    parts
}

/// Appends the key of a text part, cut before a featuring marker when asked to.
fn push_text(text: &str, ignore_featuring: bool, at_start: bool, key: &mut String) {
    let text = if ignore_featuring {
        before_featuring(text, at_start)
    } else {
        text
    };
    text.chars().for_each(|c| push_base(c, key));
}

/// Appends a version group without its filler and remaster words ("(Live Version, 2011
/// Remaster)" keys like "(Live)").
fn push_version(words: &[String], key: &mut String) {
    let remastered = words.iter().any(|w| SAME_SONG_WORDS.contains(&w.as_str()));
    for w in words {
        let year = w.len() == 4 && w.bytes().all(|b| b.is_ascii_digit());
        let noise = SAME_SONG_WORDS.contains(&w.as_str())
            || FILLER_WORDS.contains(&w.as_str())
            || (remastered && year);
        if !noise {
            key.push_str(w);
        }
    }
}

/// Key of a track title (see the module documentation): `ignore_featuring` drops
/// featuring parts, `keep_versions` keeps version groups ("(Live)") in the key.
pub fn title_key(title: &str, ignore_featuring: bool, keep_versions: bool) -> String {
    let folded = fold(title);
    let mut key = String::with_capacity(folded.len());
    for (i, part) in split_parts(&folded, true).into_iter().enumerate() {
        match part {
            Part::Text(t) => push_text(t, ignore_featuring, i == 0, &mut key),
            Part::Group(g) => {
                let w = words(g);
                match classify(&w) {
                    Group::Featuring if ignore_featuring => {}
                    Group::SameSong => {}
                    Group::Version if !keep_versions => {}
                    Group::Version => push_version(&w, &mut key),
                    Group::Featuring | Group::Other => w.iter().for_each(|x| key.push_str(x)),
                }
            }
        }
    }
    key
}

/// Key of an artist name (see the module documentation); `ignore_featuring` makes
/// "A feat. B", "A ft B" and "A (feat. B)" key as "A".
pub fn artist_key(artist: &str, ignore_featuring: bool) -> String {
    let folded = fold(artist);
    let name = folded.trim();
    let name = match name.strip_prefix("the ") {
        Some(rest) => rest,
        None => name.strip_suffix(", the").unwrap_or(name),
    };
    let mut key = String::with_capacity(name.len());
    for (i, part) in split_parts(name, false).into_iter().enumerate() {
        match part {
            Part::Text(t) => push_text(t, ignore_featuring, i == 0, &mut key),
            Part::Group(g) => {
                let w = words(g);
                if !(ignore_featuring && classify(&w) == Group::Featuring) {
                    w.iter().for_each(|x| key.push_str(x));
                }
            }
        }
    }
    key
}

/// Key of an album title: like a track title with versions and featuring parts kept,
/// so "Album (Deluxe Edition)" and "Album (2011 Remaster)" key as "Album" but
/// "Album (Live)" does not.
pub fn album_key(album: &str) -> String {
    title_key(album, false, true)
}

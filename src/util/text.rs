//! Text helpers: case folding, title case, natural ordering, duration and
//! number formatting, FNV-1a hashes and URL encoding.

use std::cmp::Ordering;
use std::fmt::Write as _;

use crate::i18n::{self, Lang};

/// Returns a case-insensitive comparison key for `s`.
///
/// Every character is lowercased (Unicode), except that `I`, `İ`, `ı` and `i`
/// all become ASCII `i`, so Turkish and English spellings compare equal; a
/// combining dot above (U+0307) right after such an `i` is dropped.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut after_i = false;
    for c in s.chars() {
        match c {
            'I' | 'i' | '\u{130}' | '\u{131}' => {
                out.push('i');
                after_i = true;
            }
            '\u{307}' if after_i => {}
            _ => {
                out.extend(c.to_lowercase());
                after_i = false;
            }
        }
    }
    out
}

/// Words [`title_case`] keeps lowercase inside a phrase.
const SMALL_WORDS: [&str; 9] = ["a", "an", "the", "of", "in", "on", "and", "or", "to"];

/// English title case (README §11 "Capitalize").
///
/// The first letter of every word is uppercased and the rest of the word is
/// left as is, so "McCartney" and "AC/DC" survive; a word whose first
/// alphanumeric character is a digit ("90s") is unchanged. The small words
/// a, an, the, of, in, on, and, or, to are lowercased unless they are the
/// first or last word or open a sub-phrase: directly after `(`, `[` or `"`,
/// or after `:`, `–`, `—` or a spaced ` - `. Words are separated by
/// whitespace, and a new word also starts after `(`, `[`, `"` and `-`.
///
/// Letters are capitalized with the case rules of the interface language
/// (§18: in Turkish `i` becomes `İ`); see [`title_case_in`].
pub fn title_case(s: &str) -> String {
    title_case_in(i18n::lang(), s)
}

/// [`title_case`] with the case rules of `lang` for the capitals. The small
/// words are English and keep the English rules.
pub fn title_case_in(lang: Lang, s: &str) -> String {
    let words = word_spans(s);
    let last = words.len().saturating_sub(1);
    let mut out = String::with_capacity(s.len());
    let mut cursor = 0;
    for (i, &(start, end)) in words.iter().enumerate() {
        let before = s.get(..start).unwrap_or_default();
        out.push_str(s.get(cursor..start).unwrap_or_default());
        let word = s.get(start..end).unwrap_or_default();
        let core = word.trim_matches(|c: char| !c.is_alphanumeric());
        let small = SMALL_WORDS.iter().any(|w| core.eq_ignore_ascii_case(w));
        if small && i != 0 && i != last && !starts_phrase(before) {
            out.push_str(&word.to_lowercase());
        } else {
            capitalize_into(lang, word, &mut out);
        }
        cursor = end;
    }
    out.push_str(s.get(cursor..).unwrap_or_default());
    out
}

fn is_word_separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, '(' | '[' | '"' | '-')
}

/// Byte ranges of the words of `s`; runs without letters or digits ("...",
/// "–") are not words.
fn word_spans(s: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = None;
    for (i, c) in s.char_indices() {
        if is_word_separator(c) {
            if let Some(st) = start.take() {
                spans.push((st, i));
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(st) = start {
        spans.push((st, s.len()));
    }
    spans.retain(|&(a, b)| {
        s.get(a..b)
            .is_some_and(|w| w.chars().any(char::is_alphanumeric))
    });
    spans
}

/// Whether a word preceded by `before` opens a sub-phrase.
fn starts_phrase(before: &str) -> bool {
    if before.ends_with(['(', '[', '"']) {
        return true;
    }
    let trimmed = before.trim_end();
    if trimmed.ends_with([':', '\u{2013}', '\u{2014}']) {
        return true;
    }
    // A spaced hyphen separates phrases; "rock-and-roll" does not.
    trimmed
        .strip_suffix('-')
        .is_some_and(|head| head.ends_with(char::is_whitespace))
}

/// Appends `word` with its first alphanumeric character uppercased (with the
/// case rules of `lang`) if it is a letter.
fn capitalize_into(lang: Lang, word: &str, out: &mut String) {
    match word.char_indices().find(|(_, c)| c.is_alphanumeric()) {
        Some((i, c)) if c.is_alphabetic() => {
            out.push_str(word.get(..i).unwrap_or_default());
            let mut buf = [0u8; 4];
            out.push_str(&i18n::to_upper_in(lang, c.encode_utf8(&mut buf)));
            out.push_str(word.get(i + c.len_utf8()..).unwrap_or_default());
        }
        _ => out.push_str(word),
    }
}

/// Natural ("human") ordering: compares [`fold`]ed text, with runs of ASCII
/// digits compared by numeric value ("Track 2" < "Track 10"). Strings that are
/// equal under that rule (e.g. "a" / "A", "01" / "1") are ordered by their raw
/// bytes, so the result is a total order.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    natural_cmp_folded(&fold(a), &fold(b)).then_with(|| a.cmp(b))
}

fn natural_cmp_folded(a: &str, b: &str) -> Ordering {
    let mut ia = a.chars().peekable();
    let mut ib = b.chars().peekable();
    loop {
        let (ca, cb) = match (ia.peek().copied(), ib.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) => (ca, cb),
        };
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let na = take_digits(&mut ia);
            let nb = take_digits(&mut ib);
            let ord = cmp_numeric(&na, &nb);
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            // A digit run against a non-digit compares like its first digit,
            // which orders the same as any other digit would.
            let ord = ca.cmp(&cb);
            if ord != Ordering::Equal {
                return ord;
            }
            ia.next();
            ib.next();
        }
    }
}

fn take_digits(it: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut digits = String::new();
    while let Some(c) = it.next_if(char::is_ascii_digit) {
        digits.push(c);
    }
    digits
}

/// Compares two ASCII digit strings by value, without overflow.
fn cmp_numeric(a: &str, b: &str) -> Ordering {
    let a = a.trim_start_matches('0');
    let b = b.trim_start_matches('0');
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// `text` broken into lines no wider than `width` at spaces (a longer word
/// stays whole on its own line).
pub(crate) fn wrap(text: &str, width: i32, measure: impl Fn(&str) -> i32) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.lines() {
        let mut line = String::new();
        for word in para.split(' ') {
            let candidate = if line.is_empty() {
                word.to_string()
            } else {
                format!("{line} {word}")
            };
            if line.is_empty() || measure(&candidate) <= width {
                line = candidate;
            } else {
                out.push(std::mem::replace(&mut line, word.to_string()));
            }
        }
        out.push(line);
    }
    out
}

/// Formats a duration as `m:ss` below one hour and `h:mm:ss` from one hour
/// (README §6.3: `1:23`, `4:56`, `3:37:23`). Partial seconds are dropped.
pub fn format_duration(ms: u64) -> String {
    let total = ms / 1000;
    let (hours, minutes, seconds) = (total / 3600, (total / 60) % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Formats `n` with `,` thousands separators (150000 → `150,000`).
pub fn format_thousands(n: u64) -> String {
    let digits = n.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// 64-bit FNV-1a hash.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// 32-bit FNV-1a hash.
pub fn fnv1a32(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5, |h, &b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

/// Percent-encodes `s` for URL query values: RFC 3986 unreserved characters
/// (`A-Z a-z 0-9 - . _ ~`) are kept, every other UTF-8 byte becomes `%XX`
/// (uppercase hex; space is `%20`).
pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_lowercases_unicode() {
        assert_eq!(fold("Hello WORLD"), "hello world");
        assert_eq!(fold("ÇAĞRI ÖZGÜR"), "çağri özgür");
        assert_eq!(fold("ΑΒΓ Δ"), "αβγ δ");
        assert_eq!(fold("Straße"), "straße");
        assert_eq!(fold(""), "");
        assert_eq!(fold("123 -_"), "123 -_");
    }

    #[test]
    fn fold_unifies_turkish_i() {
        assert_eq!(fold("Iıİi"), "iiii");
        assert_eq!(fold("İSTANBUL"), "istanbul");
        assert_eq!(fold("ISTANBUL"), "istanbul");
        assert_eq!(fold("Işık"), fold("IŞIK"));
        assert_eq!(fold("Işık"), "işik");
        assert_eq!(fold("DİYARBAKIR"), fold("diyarbakır"));
    }

    #[test]
    fn fold_drops_combining_dot_after_i() {
        assert_eq!(fold("i\u{307}"), "i");
        assert_eq!(fold("I\u{307}stanbul"), "istanbul");
        assert_eq!(fold("i\u{307}\u{307}x"), "ix");
        // Elsewhere the combining dot is kept.
        assert_eq!(fold("a\u{307}"), "a\u{307}");
        assert_eq!(fold("i a\u{307}"), "i a\u{307}");
    }

    #[test]
    fn title_case_small_words() {
        assert_eq!(title_case("the lord of the rings"), "The Lord of the Rings");
        assert_eq!(title_case("back in black"), "Back in Black");
        assert_eq!(title_case("a day in the life"), "A Day in the Life");
        assert_eq!(
            title_case("something to talk about"),
            "Something to Talk About"
        );
        assert_eq!(title_case("rock and roll or not"), "Rock and Roll or Not");
        assert_eq!(title_case("an end on a high"), "An End on a High");
        assert_eq!(title_case("THE END OF THE WORLD"), "THE END of the WORLD");
        assert_eq!(title_case("Lights Of The City"), "Lights of the City");
    }

    #[test]
    fn title_case_follows_the_language_case_rules() {
        assert_eq!(
            title_case_in(Lang::En, "istanbul ve izmir"),
            "Istanbul Ve Izmir"
        );
        assert_eq!(
            title_case_in(Lang::Tr, "istanbul ve izmir"),
            "\u{130}stanbul Ve \u{130}zmir"
        );
        assert_eq!(title_case_in(Lang::Tr, "ılık rüzgâr"), "Ilık Rüzgâr");
        // The English small words keep the English rules.
        assert_eq!(title_case_in(Lang::Tr, "BACK IN BLACK"), "BACK in BLACK");
        assert_eq!(
            title_case_in(Lang::Tr, "lights of the city"),
            "Lights of the City"
        );
    }

    #[test]
    fn title_case_first_and_last_words() {
        assert_eq!(title_case("the"), "The");
        assert_eq!(title_case("of"), "Of");
        assert_eq!(title_case("what we turn on"), "What We Turn On");
        assert_eq!(title_case("live - the best of"), "Live - The Best Of");
        assert_eq!(title_case("star wars: a new hope"), "Star Wars: A New Hope");
        assert_eq!(title_case("the calm – the storm"), "The Calm – The Storm");
        assert_eq!(
            title_case("the calm — in the storm"),
            "The Calm — In the Storm"
        );
    }

    #[test]
    fn title_case_keeps_rest_of_word() {
        assert_eq!(title_case("McCartney"), "McCartney");
        assert_eq!(title_case("AC/DC"), "AC/DC");
        assert_eq!(title_case("ac/dc live"), "Ac/dc Live");
        assert_eq!(title_case("iPhone song"), "IPhone Song");
        assert_eq!(title_case("don't stop"), "Don't Stop");
    }

    #[test]
    fn title_case_boundaries() {
        assert_eq!(title_case("rock-and-roll"), "Rock-and-Roll");
        assert_eq!(title_case("x-ray vision"), "X-Ray Vision");
        assert_eq!(
            title_case("dancing in the dark (live in berlin)"),
            "Dancing in the Dark (Live in Berlin)"
        );
        assert_eq!(title_case("song (the remix)"), "Song (The Remix)");
        assert_eq!(title_case("hymn [of the sea]"), "Hymn [Of the Sea]");
        assert_eq!(
            title_case("he said \"go to the store\""),
            "He Said \"Go to the Store\""
        );
        assert_eq!(title_case("\"the\" and more"), "\"The\" and More");
    }

    #[test]
    fn title_case_punctuation_and_digits() {
        assert_eq!(title_case("'til tuesday"), "'Til Tuesday");
        assert_eq!(title_case("90s kids"), "90s Kids");
        assert_eq!(title_case("love of, my life"), "Love of, My Life");
        assert_eq!(title_case("¿qué pasa?"), "¿Qué Pasa?");
        assert_eq!(title_case("... and then"), "... And Then");
    }

    #[test]
    fn title_case_whitespace_and_unicode() {
        assert_eq!(title_case(""), "");
        assert_eq!(title_case("   "), "   ");
        assert_eq!(title_case("  spaced   out  "), "  Spaced   Out  ");
        assert_eq!(title_case("tab\tsep\nline"), "Tab\tSep\nLine");
        assert_eq!(title_case("çılgın şarkı"), "Çılgın Şarkı");
        assert_eq!(title_case("éte à paris"), "Éte À Paris");
        assert_eq!(title_case("straße"), "Straße");
        assert_eq!(title_case("ßa"), "SSa");
    }

    #[test]
    fn natural_cmp_numbers() {
        assert_eq!(natural_cmp("Track 2", "Track 10"), Ordering::Less);
        assert_eq!(natural_cmp("Track 10", "Track 2"), Ordering::Greater);
        assert_eq!(natural_cmp("x9", "x10"), Ordering::Less);
        assert_eq!(natural_cmp("a2b", "a2c"), Ordering::Less);
        assert_eq!(natural_cmp("a1", "a1b"), Ordering::Less);
        assert_eq!(
            natural_cmp("a12345678901234567890123456789", "a2"),
            Ordering::Greater
        );
        assert_eq!(natural_cmp("1.10", "1.9"), Ordering::Greater);
    }

    #[test]
    fn natural_cmp_case_and_ties() {
        // Equal under folding: raw bytes break the tie deterministically.
        assert_eq!(natural_cmp("a", "A"), Ordering::Greater);
        assert_eq!(natural_cmp("A", "a"), Ordering::Less);
        assert_eq!(natural_cmp("abc", "abc"), Ordering::Equal);
        assert_eq!(natural_cmp("file01", "file1"), Ordering::Less);
        assert_eq!(natural_cmp("b", "A"), Ordering::Greater);
        assert_eq!(natural_cmp("Işık", "işık"), Ordering::Less);
        assert_eq!(natural_cmp("", "a"), Ordering::Less);
        assert_eq!(natural_cmp("", ""), Ordering::Equal);
    }

    #[test]
    fn natural_cmp_digits_versus_other_chars() {
        assert_eq!(natural_cmp("1", "a"), Ordering::Less);
        assert_eq!(natural_cmp("-1", "1"), Ordering::Less);
        assert_eq!(natural_cmp("a 1", "a1"), Ordering::Less);
    }

    #[test]
    fn natural_cmp_sorts_lists() {
        let mut v = vec!["track10", "Track2", "track1", "TRACK3", "Track 1", "intro"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            v,
            ["intro", "Track 1", "track1", "Track2", "TRACK3", "track10"]
        );
    }

    #[test]
    fn natural_cmp_is_a_total_order() {
        let items = [
            "", "a", "A", "a1", "a01", "a10", "a2", "a 2", "b", "B1", "ı", "I", "İ", "i\u{307}",
            "10", "9", "09", "x-1", "x1", "é", "z", "~", "1a", "1", "a1b", "a1a",
        ];
        for a in items {
            assert_eq!(natural_cmp(a, a), Ordering::Equal);
            for b in items {
                assert_eq!(
                    natural_cmp(a, b),
                    natural_cmp(b, a).reverse(),
                    "{a:?} {b:?}"
                );
                if a != b {
                    assert_ne!(natural_cmp(a, b), Ordering::Equal, "{a:?} {b:?}");
                }
                for c in items {
                    if natural_cmp(a, b) == Ordering::Less && natural_cmp(b, c) == Ordering::Less {
                        assert_eq!(natural_cmp(a, c), Ordering::Less, "{a:?} {b:?} {c:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn format_duration_readme_values() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(999), "0:00");
        assert_eq!(format_duration(1_000), "0:01");
        assert_eq!(format_duration(83_000), "1:23");
        assert_eq!(format_duration(296_000), "4:56");
        assert_eq!(format_duration(296_999), "4:56");
        assert_eq!(format_duration(3_599_999), "59:59");
        assert_eq!(format_duration(3_600_000), "1:00:00");
        assert_eq!(format_duration(13_043_000), "3:37:23");
        assert_eq!(format_duration(36_000_000), "10:00:00");
        assert_eq!(format_duration(u64::MAX), "5124095576030:25:51");
    }

    #[test]
    fn format_thousands_groups() {
        assert_eq!(format_thousands(0), "0");
        assert_eq!(format_thousands(7), "7");
        assert_eq!(format_thousands(999), "999");
        assert_eq!(format_thousands(1_000), "1,000");
        assert_eq!(format_thousands(46_000), "46,000");
        assert_eq!(format_thousands(150_000), "150,000");
        assert_eq!(format_thousands(1_234_567), "1,234,567");
        assert_eq!(format_thousands(u64::MAX), "18,446,744,073,709,551,615");
    }

    #[test]
    fn fnv_known_vectors() {
        assert_eq!(fnv1a32(b""), 0x811c_9dc5);
        assert_eq!(fnv1a32(b"a"), 0xe40c_292c);
        assert_eq!(fnv1a32(b"foobar"), 0xbf9c_f968);
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
        assert_ne!(
            fnv1a64("Northern Static|Low Tide Radio".as_bytes()),
            fnv1a64("Northern Static|Low Tide Radio ".as_bytes())
        );
    }

    #[test]
    fn url_encode_rfc3986() {
        assert_eq!(url_encode(""), "");
        assert_eq!(url_encode("abcXYZ019-._~"), "abcXYZ019-._~");
        assert_eq!(url_encode("a b"), "a%20b");
        assert_eq!(url_encode("a+b&c=d/e?f#g"), "a%2Bb%26c%3Dd%2Fe%3Ff%23g");
        assert_eq!(url_encode("Mötley Crüe"), "M%C3%B6tley%20Cr%C3%BCe");
        assert_eq!(url_encode("Ç"), "%C3%87");
        assert_eq!(url_encode("’"), "%E2%80%99");
        assert_eq!(url_encode("%"), "%25");
        assert_eq!(url_encode("Harbour Lights"), "Harbour%20Lights");
    }
}

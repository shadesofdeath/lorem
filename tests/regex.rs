//! The tag editor's regular-expression engine (`util::regex`): syntax, leftmost-first
//! matching, captures, replacement, case-insensitivity with non-ASCII text, error
//! positions, and robustness (pathological patterns, step budget, long texts).

use lorem::util::regex::{
    escape, MatchError, Regex, RegexErrorKind, DEFAULT_STEP_LIMIT, MAX_REPEAT,
};
use std::ops::Range;
use std::time::{Duration, Instant};

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| panic!("{pattern:?}: {e}"))
}

fn span(r: Option<(usize, usize)>) -> Option<Range<usize>> {
    r.map(|(s, e)| s..e)
}

/// (pattern, text, leftmost match)
type FindCase = (&'static str, &'static str, Option<(usize, usize)>);

const FIND: &[FindCase] = &[
    // literals and the empty pattern
    ("abc", "xabcx", Some((1, 4))),
    ("abc", "ab", None),
    ("", "abc", Some((0, 0))),
    ("", "", Some((0, 0))),
    // dot
    ("a.c", "abc", Some((0, 3))),
    ("a.c", "a\nc", None),
    ("a.c", "a\rc", Some((0, 3))),
    (".", "€", Some((0, 3))),
    // anchors on the whole text
    ("^abc", "abcabc", Some((0, 3))),
    ("^abc", "xabc", None),
    ("abc$", "abcabc", Some((3, 6))),
    ("abc$", "abc\n", None),
    ("^$", "", Some((0, 0))),
    ("^$", "a", None),
    ("a^b", "a^b", None),
    ("^a|b$", "xab", Some((2, 3))),
    // greedy quantifiers
    ("a*", "", Some((0, 0))),
    ("a*", "aaa", Some((0, 3))),
    ("a*", "baaa", Some((0, 0))),
    ("a+", "baa", Some((1, 3))),
    ("a?b", "ab", Some((0, 2))),
    ("a?b", "b", Some((0, 1))),
    ("a{2}", "aaa", Some((0, 2))),
    ("a{2}", "a", None),
    ("a{2,}", "aaaa", Some((0, 4))),
    ("a{1,2}", "aaa", Some((0, 2))),
    ("a{0}b", "ab", Some((1, 2))),
    ("a{0,0}", "a", Some((0, 0))),
    ("(?:ab){2,3}", "abababab", Some((0, 6))),
    // lazy quantifiers
    ("a*?", "aaa", Some((0, 0))),
    ("a+?", "aaa", Some((0, 1))),
    ("a??b", "ab", Some((0, 2))),
    ("a{2,3}?", "aaaa", Some((0, 2))),
    ("a{2,}?", "aaaa", Some((0, 2))),
    ("<.+>", "<a><b>", Some((0, 6))),
    ("<.+?>", "<a><b>", Some((0, 3))),
    ("a.*?c", "abcbc", Some((0, 3))),
    ("a.*c", "abcbc", Some((0, 5))),
    // alternation is leftmost-first, not longest
    ("cat|dog", "hotdog", Some((3, 6))),
    ("a|ab", "ab", Some((0, 1))),
    ("ab|a", "ab", Some((0, 2))),
    ("|a", "a", Some((0, 0))),
    ("a|", "b", Some((0, 0))),
    ("(?:a|b)+", "xbaab", Some((1, 5))),
    // classes
    ("\\d+", "abc 123 def", Some((4, 7))),
    ("\\d", "\u{663}", None),
    ("\\D+", "12ab34", Some((2, 4))),
    ("\\w+", "  héllo_wörld!", Some((2, 15))),
    ("\\W+", "ab, cd", Some((2, 4))),
    ("\\s+", "a \t\nb", Some((1, 4))),
    ("\\s", "a\u{3000}b", Some((1, 4))),
    ("\\S+", "  ab  ", Some((2, 4))),
    ("[abc]+", "xxbcaxx", Some((2, 5))),
    ("[^abc]+", "abxyc", Some((2, 4))),
    ("[a-z]+", "ABcdE", Some((2, 4))),
    ("[\\d_-]+", "ab12_-3x", Some((2, 7))),
    ("[]a]+", "x]a]", Some((1, 4))),
    ("[^]a]+", "]a]xy", Some((3, 5))),
    ("[a-]+", "x-a-", Some((1, 4))),
    ("[-a]+", "x-a-", Some((1, 4))),
    ("[a\\-z]+", "b-az", Some((1, 4))),
    ("[\\]\\[]+", "a[]b", Some((1, 3))),
    ("[.]", "a.b", Some((1, 2))),
    ("[ä-ö]+", "zäöz", Some((1, 5))),
    ("[\\s\\d]+", "a 1 b", Some((1, 4))),
    ("[^\\W\\d]+", "12ab3", Some((2, 4))),
    ("[a-\\d]+", "x-a1", Some((1, 4))),
    // word boundaries (words of \w characters)
    ("\\bcat\\b", "concat cat", Some((7, 10))),
    ("\\Bcat", "concat", Some((3, 6))),
    ("\\b", "", None),
    ("\\B", "", Some((0, 0))),
    ("\\bçay\\b", "bir çay", Some((4, 8))),
    // escapes
    ("\\.", "a.b", Some((1, 2))),
    ("\\$\\^", "$^", Some((0, 2))),
    ("\\(\\)\\[\\]\\{\\}", "x()[]{}", Some((1, 7))),
    ("\\|\\*\\+\\?\\\\\\/\\-", "|*+?\\/-", Some((0, 7))),
    ("\\t\\n\\r", "a\t\n\rb", Some((1, 4))),
    ("\\#\\,\\:", "#,:", Some((0, 3))),
    ("}", "a}", Some((1, 2))),
    ("]", "a]", Some((1, 2))),
    // UTF-8: offsets are bytes and always fall on character boundaries
    ("ü+", "güüt", Some((1, 5))),
    ("ğ.", "ağaç", Some((1, 4))),
    ("😀+", "a😀😀b", Some((1, 9))),
    // groups
    ("(a)(b)", "ab", Some((0, 2))),
    ("(a*)*b", "aaab", Some((0, 4))),
    ("(a|b)*c", "ababc", Some((0, 5))),
    ("(?:)", "x", Some((0, 0))),
    ("()*", "x", Some((0, 0))),
    ("(a*)+$", "aab", Some((3, 3))),
    // zero-width groups under quantifiers end
    ("(?:\\b)*x", "ab x", Some((3, 4))),
    ("(?:^)*a", "ba", Some((1, 2))),
    ("(?:a?)+b", "aab", Some((0, 3))),
    ("(|a)*b", "aab", Some((0, 3))),
];

#[test]
fn find_follows_leftmost_first_semantics() {
    for &(pattern, text, expected) in FIND {
        let r = re(pattern);
        assert_eq!(r.find(text), span(expected), "{pattern:?} on {text:?}");
        assert_eq!(
            r.is_match(text),
            expected.is_some(),
            "{pattern:?} on {text:?}"
        );
        assert_eq!(
            r.try_find(text),
            Ok(span(expected)),
            "{pattern:?} on {text:?}"
        );
    }
}

/// (pattern, text, leftmost match) with case-insensitive matching.
const FOLD: &[FindCase] = &[
    ("(?i)hello", "Say HELLO", Some((4, 9))),
    ("(?i)HeLLo", "hello", Some((0, 5))),
    ("(?i)çağ", "ÇAĞRI", Some((0, 5))),
    ("(?i)ÇAĞ", "çağrı", Some((0, 5))),
    ("(?i)ß", "STRAẞE", Some((4, 7))),
    ("(?i)ẞ", "straße", Some((4, 6))),
    ("(?i)σ", "Σ", Some((0, 2))),
    ("(?i)Σ", "σ", Some((0, 2))),
    ("(?i)k", "\u{212A}", Some((0, 3))),
    ("(?i)[a-z]+", "ABC1", Some((0, 3))),
    ("(?i)[A-Z]+", "abc1", Some((0, 3))),
    ("(?i)[^a-z]", "ABC1", Some((3, 4))),
    ("(?i)[ä-ö]+", "ÄÖ", Some((0, 4))),
    ("(?i)[ẞ]", "ß", Some((0, 2))),
    ("(?i)[ß]", "ẞ", Some((0, 3))),
    ("(?i)\\w+", "ÉTÉ", Some((0, 5))),
    ("(?i)a\\b", "A B", Some((0, 1))),
    // Turkish i: only I and i pair up (see the module documentation)
    ("(?i)i", "I", Some((0, 1))),
    ("(?i)I", "i", Some((0, 1))),
    ("(?i)i", "İ", None),
    ("(?i)i", "ı", None),
    ("(?i)İ", "i", None),
    ("(?i)İ", "İ", Some((0, 2))),
    ("(?i)ı", "I", None),
    ("(?i)ı", "ı", Some((0, 2))),
    ("(?i)I", "ı", None),
    ("(?i)[iIİı]+", "İıIi", Some((0, 6))),
];

#[test]
fn case_insensitive_matching_uses_simple_folding() {
    for &(pattern, text, expected) in FOLD {
        let r = re(pattern);
        assert!(r.is_case_insensitive(), "{pattern:?}");
        assert_eq!(r.find(text), span(expected), "{pattern:?} on {text:?}");
        // The option is the same as the leading flag.
        let bare = pattern.strip_prefix("(?i)").unwrap_or(pattern);
        let option = Regex::with_options(bare, true).expect("pattern");
        assert_eq!(
            option.find(text),
            span(expected),
            "{bare:?} (option) on {text:?}"
        );
    }
    assert!(!re("hello").is_match("HELLO"));
    assert!(!re("hello").is_case_insensitive());
    assert!(!Regex::with_options("ÇAĞ", false)
        .expect("pattern")
        .is_match("çağ"));
}

/// (pattern, text, groups of the leftmost match)
type CaptureCase = (
    &'static str,
    &'static str,
    &'static [Option<(usize, usize)>],
);

const CAPTURES: &[CaptureCase] = &[
    ("(a)(b)?", "a", &[Some((0, 1)), Some((0, 1)), None]),
    (
        "(\\d+)-(\\d+)",
        "tel 12-345",
        &[Some((4, 10)), Some((4, 6)), Some((7, 10))],
    ),
    (
        "(a|ab)(c|bcd)(d*)",
        "abcd",
        &[Some((0, 4)), Some((0, 1)), Some((1, 4)), Some((4, 4))],
    ),
    ("(a)|b", "b", &[Some((0, 1)), None]),
    (
        "((a)(b))",
        "ab",
        &[Some((0, 2)), Some((0, 2)), Some((0, 1)), Some((1, 2))],
    ),
    ("(a)*", "aaa", &[Some((0, 3)), Some((2, 3))]),
    ("(a*)+", "b", &[Some((0, 0)), Some((0, 0))]),
    ("(a*)*", "b", &[Some((0, 0)), None]),
    ("(?:(a)|b)+", "ab", &[Some((0, 2)), Some((0, 1))]),
    (
        "(.*?)(\\d+)",
        "ab123",
        &[Some((0, 5)), Some((0, 2)), Some((2, 5))],
    ),
    (
        "(.*)(\\d+)",
        "ab123",
        &[Some((0, 5)), Some((0, 4)), Some((4, 5))],
    ),
    ("(?:x(\\w))+", "xaxbxc", &[Some((0, 6)), Some((5, 6))]),
    (
        "(é+)(.)",
        "aééb",
        &[Some((1, 6)), Some((1, 5)), Some((5, 6))],
    ),
    (
        "(?:(a)|(b))+",
        "ab",
        &[Some((0, 2)), Some((0, 1)), Some((1, 2))],
    ),
];

#[test]
fn captures_report_group_spans() {
    for &(pattern, text, groups) in CAPTURES {
        let r = re(pattern);
        assert_eq!(r.captures_len(), groups.len(), "{pattern:?}");
        let caps = r
            .captures(text)
            .unwrap_or_else(|| panic!("{pattern:?} on {text:?}: no match"));
        assert_eq!(caps.len(), groups.len(), "{pattern:?}");
        assert!(!caps.is_empty());
        for (i, g) in groups.iter().enumerate() {
            assert_eq!(caps.get(i), span(*g), "{pattern:?} on {text:?}, group {i}");
        }
        assert_eq!(caps.get(groups.len()), None, "{pattern:?}: missing group");
        assert_eq!(r.try_captures(text), Ok(Some(caps)));
    }
    assert_eq!(re("a(b)").captures("xyz"), None);
}

/// (pattern, text, replacement, `replace_all` result)
const REPLACE: &[(&str, &str, &str, &str)] = &[
    ("a", "banana", "o", "bonono"),
    // empty matches advance by one character; one may follow a non-empty match
    ("x*", "abxd", "-", "-a-b--d-"),
    ("", "abc", "-", "-a-b-c-"),
    ("", "", "-", "-"),
    ("a*", "baaac", "-", "-b--c-"),
    ("", "çü", "|", "|ç|ü|"),
    ("ö", "höhö", "oe", "hoehoe"),
    ("€", "1€ 2€", "EUR", "1EUR 2EUR"),
    // group references
    ("(\\w+) (\\w+)", "hello world", "$2 $1", "world hello"),
    ("(\\w+)", "ab cd", "<$1>", "<ab> <cd>"),
    ("(\\w+)", "ab", "${1}x", "abx"),
    ("(\\w+)", "ab", "$1x", "abx"),
    ("(a)", "a", "$10", ""),
    ("(a)", "a", "${1}0", "a0"),
    ("(a)", "a", "$01", "a"),
    ("a", "a", "$0$0", "aa"),
    ("(a)|b", "ab", "[$1]", "[a][]"),
    // literal dollars and unknown groups
    ("a", "a", "$$", "$"),
    ("a", "a", "$$1", "$1"),
    ("a", "a", "$", "$"),
    ("a", "a", "$x", "$x"),
    ("a", "a", "${x}", "${x}"),
    ("a", "a", "${", "${"),
    ("a", "a", "${1", "${1"),
    ("a", "a", "$5", ""),
    ("a", "a", "${99999999999999999999999}", ""),
    ("a", "a", "ü$0ü", "üaü"),
    // anchors and boundaries
    ("\\s+", "  a  b  ", " ", " a b "),
    ("^", "abc", ">", ">abc"),
    ("$", "abc", "<", "abc<"),
    ("\\b", "ab cd", "|", "|ab| |cd|"),
    ("(?i)A", "aAa", "b", "bbb"),
    ("x", "abc", "y", "abc"),
];

#[test]
fn replace_all_expands_groups_and_advances_past_empty_matches() {
    for &(pattern, text, replacement, expected) in REPLACE {
        let r = re(pattern);
        assert_eq!(
            r.replace_all(text, replacement),
            expected,
            "{pattern:?} on {text:?} with {replacement:?}"
        );
        assert_eq!(
            r.try_replace_all(text, replacement).as_deref(),
            Ok(expected)
        );
    }
}

#[test]
fn replace_first_replaces_only_the_leftmost_match() {
    let cases = [
        ("o", "foo boo", "0", "f0o boo"),
        ("x", "abc", "y", "abc"),
        ("", "abc", "-", "-abc"),
        ("(\\d+)", "a1b22", "<$1>", "a<1>b22"),
        ("b+", "abbbcb", "", "acb"),
    ];
    for (pattern, text, replacement, expected) in cases {
        let r = re(pattern);
        assert_eq!(r.replace_first(text, replacement), expected, "{pattern:?}");
        assert_eq!(
            r.try_replace_first(text, replacement).as_deref(),
            Ok(expected)
        );
    }
}

#[test]
fn find_iter_lists_non_overlapping_matches() {
    // (pattern, text, all matches)
    type IterCase = (&'static str, &'static str, &'static [(usize, usize)]);
    let cases: &[IterCase] = &[
        ("\\d+", "a1b22c333", &[(1, 2), (3, 5), (6, 9)]),
        ("a*", "baaac", &[(0, 0), (1, 4), (4, 4), (5, 5)]),
        ("", "çü", &[(0, 0), (2, 2), (4, 4)]),
        ("\\w+", "", &[]),
        ("aa", "aaaaa", &[(0, 2), (2, 4)]),
        ("^a", "aaa", &[(0, 1)]),
    ];
    for &(pattern, text, expected) in cases {
        let r = re(pattern);
        let mut it = r.find_iter(text);
        let found: Vec<Range<usize>> = it.by_ref().collect();
        let expected: Vec<Range<usize>> = expected.iter().map(|&(s, e)| s..e).collect();
        assert_eq!(found, expected, "{pattern:?} on {text:?}");
        assert!(!it.exhausted());
        assert_eq!(it.next(), None, "{pattern:?}: fused");
    }
}

/// (pattern, error kind, byte position)
const ERRORS: &[(&str, RegexErrorKind, usize)] = &[
    ("(", RegexErrorKind::UnclosedGroup, 0),
    ("a(b", RegexErrorKind::UnclosedGroup, 1),
    ("(a(b)", RegexErrorKind::UnclosedGroup, 0),
    ("ü(", RegexErrorKind::UnclosedGroup, 2),
    (")", RegexErrorKind::UnmatchedParen, 0),
    ("a)b", RegexErrorKind::UnmatchedParen, 1),
    ("(?i))", RegexErrorKind::UnmatchedParen, 4),
    ("[a", RegexErrorKind::UnclosedClass, 0),
    ("x[^", RegexErrorKind::UnclosedClass, 1),
    ("[]", RegexErrorKind::UnclosedClass, 0),
    ("[a-", RegexErrorKind::UnclosedClass, 0),
    ("*a", RegexErrorKind::NothingToRepeat, 0),
    ("a|*", RegexErrorKind::NothingToRepeat, 2),
    ("(*)", RegexErrorKind::NothingToRepeat, 1),
    ("(?:+)", RegexErrorKind::NothingToRepeat, 3),
    ("^*", RegexErrorKind::NothingToRepeat, 1),
    ("$+", RegexErrorKind::NothingToRepeat, 1),
    ("\\b{2}", RegexErrorKind::NothingToRepeat, 2),
    ("a**", RegexErrorKind::NothingToRepeat, 2),
    ("a{2}{3}", RegexErrorKind::NothingToRepeat, 4),
    ("a???", RegexErrorKind::NothingToRepeat, 3),
    ("{2}", RegexErrorKind::NothingToRepeat, 0),
    ("a{2", RegexErrorKind::InvalidRepeat, 1),
    ("a{x}", RegexErrorKind::InvalidRepeat, 1),
    ("a{", RegexErrorKind::InvalidRepeat, 1),
    ("a{,2}", RegexErrorKind::InvalidRepeat, 1),
    ("a{3,2}", RegexErrorKind::InvalidRepeat, 1),
    ("a{1001}", RegexErrorKind::RepeatTooLarge, 1),
    ("a{1,1001}", RegexErrorKind::RepeatTooLarge, 1),
    ("a{99999999999}", RegexErrorKind::RepeatTooLarge, 1),
    ("[z-a]", RegexErrorKind::InvalidRange, 1),
    ("x[b-a]", RegexErrorKind::InvalidRange, 2),
    ("\\q", RegexErrorKind::InvalidEscape, 0),
    ("ab\\", RegexErrorKind::InvalidEscape, 2),
    ("[a\\", RegexErrorKind::InvalidEscape, 2),
    ("\\p{L}", RegexErrorKind::InvalidEscape, 0),
    ("\\x41", RegexErrorKind::InvalidEscape, 0),
    ("\\A", RegexErrorKind::InvalidEscape, 0),
    ("\\0", RegexErrorKind::InvalidEscape, 0),
    ("[\\b]", RegexErrorKind::InvalidEscape, 1),
    ("\\é", RegexErrorKind::InvalidEscape, 0),
    ("(a)\\1", RegexErrorKind::Backreference, 3),
    ("[\\1]", RegexErrorKind::Backreference, 1),
    ("\\k<x>", RegexErrorKind::Backreference, 0),
    ("(?P=x)", RegexErrorKind::Backreference, 0),
    ("(?=a)", RegexErrorKind::Lookaround, 0),
    ("(?!a)", RegexErrorKind::Lookaround, 0),
    ("x(?<=a)", RegexErrorKind::Lookaround, 1),
    ("(?<!a)", RegexErrorKind::Lookaround, 0),
    ("(?<n>a)", RegexErrorKind::NamedGroup, 0),
    ("(?P<n>a)", RegexErrorKind::NamedGroup, 0),
    ("(?'n'a)", RegexErrorKind::NamedGroup, 0),
    ("(?>a)", RegexErrorKind::UnsupportedGroup, 0),
    ("a(?i)b", RegexErrorKind::UnsupportedGroup, 1),
    ("(?s)a", RegexErrorKind::UnsupportedGroup, 0),
    ("(?-i)a", RegexErrorKind::UnsupportedGroup, 0),
    ("(?i:a)", RegexErrorKind::UnsupportedGroup, 0),
    ("(?", RegexErrorKind::UnsupportedGroup, 0),
    ("(?#c)", RegexErrorKind::UnsupportedGroup, 0),
    ("a*+", RegexErrorKind::Possessive, 2),
    ("a{2}+", RegexErrorKind::Possessive, 4),
    ("€*+", RegexErrorKind::Possessive, 4),
    ("(?:a{1000}){1000}", RegexErrorKind::TooLarge, 0),
];

#[test]
fn invalid_patterns_report_kind_and_position() {
    for &(pattern, kind, position) in ERRORS {
        let e = Regex::new(pattern).expect_err(pattern);
        assert_eq!((e.kind, e.position), (kind, position), "{pattern:?}: {e}");
        assert!(!e.message.is_empty());
        assert!(e.to_string().contains(&format!("position {position}")));
    }
    let deep = format!("{}a{}", "(".repeat(150), ")".repeat(150));
    let e = Regex::new(&deep).expect_err("deep");
    assert_eq!((e.kind, e.position), (RegexErrorKind::TooDeep, 100));
    // Nesting below the limit is fine.
    let ok = format!("{}a{}", "(".repeat(90), ")".repeat(90));
    assert_eq!(re(&ok).captures_len(), 91);
}

#[test]
fn repetition_bounds_are_capped() {
    let max = re(&format!("a{{{MAX_REPEAT}}}"));
    assert!(max.is_match(&"a".repeat(1000)));
    assert!(!max.is_match(&"a".repeat(999)));
    assert_eq!(re("a{0,1000}").find(&"a".repeat(1200)), Some(0..1000));
    // Repeating nothing compiles to nothing, however often.
    let empty = re("(?:(?:(?:){1000}){1000}){1000}x");
    assert_eq!(empty.find("ax"), Some(1..2));
}

#[test]
fn pathological_patterns_return_quickly() {
    let t = Instant::now();
    let a = "a".repeat(10_000);
    assert_eq!(re("(a*)*b").find(&a), None);
    assert_eq!(
        re("(a*)*b").try_find(&a),
        Ok(None),
        "remembered states: no budget needed"
    );
    assert_eq!(re("(a|aa)*c").find(&a), None);
    assert_eq!(re("(?:a+)+$").find(&format!("{a}!")), None);
    assert_eq!(re("(?:a+)+!$").find(&format!("{a}!")), Some(0..10_001));
    let words = format!("{}!", "word ".repeat(2000));
    assert_eq!(
        re("(\\w+\\s?)*$").find(&words),
        Some(words.len()..words.len())
    );
    assert!(re("(x+x+)+y").find(&"x".repeat(5000)).is_none());
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
}

#[test]
fn step_budget_stops_a_search_and_counts_as_no_match() {
    let text = "ab".repeat(10_000);
    let r = re("(?:a|b)*c").with_step_limit(1000);
    assert_eq!(r.step_limit(), 1000);
    assert_eq!(re("a").step_limit(), DEFAULT_STEP_LIMIT);
    assert_eq!(r.try_find(&text), Err(MatchError::BudgetExceeded));
    assert_eq!(r.try_is_match(&text), Err(MatchError::BudgetExceeded));
    assert_eq!(r.try_captures(&text), Err(MatchError::BudgetExceeded));
    assert_eq!(r.find(&text), None);
    assert!(!r.is_match(&text));
    assert_eq!(r.captures(&text), None);
    let mut it = r.find_iter(&text);
    assert_eq!(it.next(), None);
    assert!(it.exhausted());
    assert_eq!(r.replace_all(&text, "x"), text, "nothing replaced");
    assert_eq!(
        r.try_replace_all(&text, "x"),
        Err(MatchError::BudgetExceeded)
    );
    assert_eq!(
        r.try_replace_first(&text, "x"),
        Err(MatchError::BudgetExceeded)
    );
    assert!(!MatchError::BudgetExceeded.to_string().is_empty());

    // The budget is per search: a search that ran out ends the replacing, earlier
    // replacements stay.
    let r = re("b|a+$").with_step_limit(200);
    let text = format!("bb{}", "a".repeat(500));
    assert_eq!(r.replace_all(&text, "x"), format!("xx{}", "a".repeat(500)));
    assert!(r.try_replace_all(&text, "x").is_err());
}

#[test]
fn long_texts_do_not_overflow_the_stack() {
    let text = "ab".repeat(100_000);
    let r = re("^(?:a|b)*$").with_step_limit(u64::MAX);
    assert_eq!(r.find(&text), Some(0..text.len()));
    let r = re("(a|b)*c").with_step_limit(u64::MAX);
    assert_eq!(r.find(&text), None);
    // Lazy loops push one state per step as well.
    let r = re("^.*?$").with_step_limit(u64::MAX);
    assert_eq!(r.find(&text), Some(0..text.len()));
}

#[test]
fn large_texts_with_many_branches_use_a_state_set() {
    // 1000 optional copies × 40 000 positions is past the bitmap size.
    let r = re("x{0,1000}y");
    let text = format!("xxy{}", "z".repeat(40_000));
    assert_eq!(r.find(&text), Some(0..3));
    let text = "xy".repeat(20_000);
    let found: Vec<Range<usize>> = r.find_iter(&text).collect();
    assert_eq!(found.len(), 20_000);
    assert_eq!(found.last(), Some(&(39_998..40_000)));
    assert_eq!(r.replace_all(&text, "-").len(), 20_000);
}

#[test]
fn escape_makes_text_literal() {
    let text = "a.b*c+d?(e)[f]{g}|h^i$j\\k/l-m\tn\no\rp ü";
    let r = re(&escape(text));
    assert_eq!(r.find(&format!("xx{text}yy")), Some(2..2 + text.len()));
    assert_eq!(escape("plain"), "plain");
    assert!(re(&escape("[")).is_match("["));
}

#[test]
fn regexes_are_shareable_between_threads() {
    fn shareable<T: Send + Sync>(_: &T) {}
    let r = re("(\\w+)@(\\w+)");
    shareable(&r);
    let caps = std::thread::scope(|s| {
        let h = s.spawn(|| r.captures("mail: ab@cd"));
        h.join().expect("thread")
    })
    .expect("match");
    assert_eq!((caps.get(1), caps.get(2)), (Some(6..8), Some(9..11)));
    assert_eq!(r.as_str(), "(\\w+)@(\\w+)");
}

#[test]
fn captures_expand_like_replacements() {
    let r = re("(\\d+)-(\\d+)");
    let text = "x 12-345 y";
    let caps = r.captures(text).expect("match");
    let mut out = String::new();
    caps.expand(text, "$2/$1 $$ ${0} $9", &mut out);
    assert_eq!(out, "345/12 $ 12-345 ");
}

//! LRC lyrics: parser, writer and position lookup (README §13.3, §13.4).
//!
//! Supported: time tags `[mm:ss]`, `[mm:ss.x]`, `[mm:ss.xx]`, `[mm:ss.xxx]` and
//! `[mm:ss:xx]` (several per line, one [`LyricLine`] each); meta tags `[ar:]`
//! `[ti:]` `[al:]` `[length:]` `[offset:±ms]` (other known tags such as
//! `[by:]` are ignored); enhanced LRC word times `<mm:ss.xx>`; UTF-8 BOM and
//! CRLF / CR line ends. In a synced file, lines without a valid time tag are
//! ignored; a timestamped empty line is kept as an empty line. Text without
//! any time tag is plain lyrics (`synced == false`, every time `None`).
//!
//! Offsets follow the LRC convention: a positive offset makes lyrics appear
//! *earlier*, i.e. a line tagged `t` is active from playback position
//! `t - offset`. Parsed times are stored unadjusted; [`active_line`] and
//! [`active_word`] take the total offset, which the UI computes as
//! `lyrics.meta.offset_ms + user_offset_ms` (user steps of ±500 ms).

/// Metadata tags of an LRC file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LrcMeta {
    pub artist: Option<String>,
    pub title: Option<String>,
    pub album: Option<String>,
    pub length_ms: Option<u32>,
    /// `[offset:]` in milliseconds; positive = lyrics earlier.
    pub offset_ms: i32,
}

/// A timed word of an enhanced LRC line (`<mm:ss.xx>word`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Word {
    pub time_ms: u32,
    /// Byte range of the word in [`LyricLine::text`] (surrounding spaces excluded).
    pub start: usize,
    pub end: usize,
}

/// One lyric line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LyricLine {
    /// Start time; `None` for plain (unsynced) text.
    pub time_ms: Option<u32>,
    pub text: String,
    /// Enhanced LRC word timings, in text order; empty when absent.
    pub words: Vec<Word>,
}

/// Parsed lyrics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lyrics {
    pub meta: LrcMeta,
    /// Sorted by time (stable) when synced, in file order otherwise.
    pub lines: Vec<LyricLine>,
    /// `true` when at least one line has a time tag.
    pub synced: bool,
}

/// Tags treated as metadata; other `[key:value]` lines stay text in plain
/// lyrics (e.g. `[Chorus: Someone]`).
const META_KEYS: [&str; 19] = [
    "ar", "ti", "al", "au", "by", "re", "ve", "length", "offset", "la", "lang", "id", "key",
    "tool", "#", "sign", "qq", "total", "hash",
];

/// Parses LRC or plain text. Never fails; malformed parts are skipped.
pub fn parse(input: &str) -> Lyrics {
    let mut meta = LrcMeta::default();
    let mut timed: Vec<LyricLine> = Vec::new();
    let mut plain: Vec<&str> = Vec::new();
    for raw in split_lines(input) {
        let line = raw.trim();
        if consume_meta(line, &mut meta) {
            continue;
        }
        let (times, rest) = split_time_tags(line);
        let Some(&first) = times.first() else {
            plain.push(line);
            continue;
        };
        let (text, words) = parse_words(rest, first);
        for &t in &times {
            timed.push(LyricLine {
                time_ms: Some(t),
                text: text.clone(),
                words: words.clone(),
            });
        }
    }
    if timed.is_empty() {
        // Plain lyrics: keep inner blank lines (stanza breaks), drop the outer ones.
        while plain.last().is_some_and(|l| l.is_empty()) {
            plain.pop();
        }
        let lead = plain.iter().take_while(|l| l.is_empty()).count();
        let lines = plain
            .into_iter()
            .skip(lead)
            .map(|text| LyricLine {
                time_ms: None,
                text: text.to_string(),
                words: Vec::new(),
            })
            .collect();
        return Lyrics {
            meta,
            lines,
            synced: false,
        };
    }
    timed.sort_by_key(|l| l.time_ms);
    Lyrics {
        meta,
        lines: timed,
        synced: true,
    }
}

/// Whether `input` contains at least one line starting with a valid time tag.
pub fn is_lrc(input: &str) -> bool {
    split_lines(input).any(|raw| !split_time_tags(raw.trim()).0.is_empty())
}

/// Index of the line active at `pos_ms`: the last line (in slice order) with
/// the greatest time `<= pos_ms + offset_ms`. `None` before the first line and
/// for plain lyrics. `offset_ms` is the total offset (see the module docs).
pub fn active_line(lines: &[LyricLine], pos_ms: u32, offset_ms: i32) -> Option<usize> {
    let target = i64::from(pos_ms) + i64::from(offset_ms);
    let mut best: Option<(usize, u32)> = None;
    for (i, line) in lines.iter().enumerate() {
        if let Some(t) = line.time_ms {
            if i64::from(t) <= target && best.is_none_or(|(_, bt)| t >= bt) {
                best = Some((i, t));
            }
        }
    }
    best.map(|(i, _)| i)
}

/// Index of the last word of `line` whose time is `<= pos_ms + offset_ms`
/// (words up to it are "sung"); `None` before the first word or without words.
pub fn active_word(line: &LyricLine, pos_ms: u32, offset_ms: i32) -> Option<usize> {
    let target = i64::from(pos_ms) + i64::from(offset_ms);
    line.words
        .iter()
        .rposition(|w| i64::from(w.time_ms) <= target)
}

/// Serializes lyrics as LRC with LF line ends: `[ar:]`, `[ti:]`, `[al:]`,
/// `[length:]` (each only when set), `[offset:]` (only when `offset_ms != 0`),
/// then the lines. `offset_ms` is the complete offset to store (typically
/// `meta.offset_ms` plus the user offset); `meta.offset_ms` is not added.
/// Times use centiseconds (`[01:23.45]`) unless milliseconds are needed
/// (`[01:23.456]`); enhanced word times are written back as `<mm:ss.xx>`.
pub fn to_lrc_string(lyrics: &Lyrics, offset_ms: i32) -> String {
    let mut out = String::new();
    let meta = &lyrics.meta;
    for (key, value) in [
        ("ar", &meta.artist),
        ("ti", &meta.title),
        ("al", &meta.album),
    ] {
        if let Some(v) = value {
            out.push('[');
            out.push_str(key);
            out.push(':');
            out.push_str(&one_line(v));
            out.push_str("]\n");
        }
    }
    if let Some(len) = meta.length_ms {
        out.push_str("[length:");
        if len % 1000 == 0 {
            out.push_str(&format!("{:02}:{:02}", len / 60_000, (len / 1000) % 60));
        } else {
            out.push_str(&format_time(len));
        }
        out.push_str("]\n");
    }
    if offset_ms != 0 {
        out.push_str(&format!("[offset:{offset_ms:+}]\n"));
    }
    for line in &lyrics.lines {
        match line.time_ms {
            Some(t) => {
                out.push('[');
                out.push_str(&format_time(t));
                out.push(']');
                out.push_str(&text_with_word_tags(line));
            }
            None => out.push_str(&one_line(&line.text)),
        }
        out.push('\n');
    }
    out
}

/// Lines of `input` without BOM; handles LF, CRLF and lone CR.
fn split_lines(input: &str) -> impl Iterator<Item = &str> {
    let s = input.strip_prefix('\u{feff}').unwrap_or(input);
    let sep = if s.contains('\n') { '\n' } else { '\r' };
    s.split(sep)
}

/// Applies the meta tags `line` consists of; `false` if it is not a meta line.
fn consume_meta(line: &str, meta: &mut LrcMeta) -> bool {
    let mut rest = line;
    let mut found = false;
    while let Some(inner) = rest.strip_prefix('[') {
        let Some((key, _)) = inner.split_once(':') else {
            break;
        };
        let key = key.trim().to_ascii_lowercase();
        if !META_KEYS.contains(&key.as_str()) {
            break;
        }
        // Brackets may nest inside a value: `[ti:Song [Live]]`. An unclosed
        // tag takes the rest of the line.
        let close = matching_bracket(inner).unwrap_or(inner.len());
        let body = inner.get(..close).unwrap_or_default();
        let value = body.split_once(':').map_or("", |(_, v)| v).trim();
        apply_meta(meta, &key, value);
        found = true;
        rest = inner.get(close + 1..).unwrap_or_default().trim_start();
    }
    found
}

/// Byte index of the `]` closing a tag whose content starts at `s`.
fn matching_bracket(s: &str) -> Option<usize> {
    let mut depth = 1usize;
    for (i, c) in s.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn apply_meta(meta: &mut LrcMeta, key: &str, value: &str) {
    match key {
        "ar" | "ti" | "al" if !value.is_empty() => {
            let v = Some(value.to_string());
            match key {
                "ar" => meta.artist = v,
                "ti" => meta.title = v,
                _ => meta.album = v,
            }
        }
        "length" => {
            if let Some(ms) = parse_time(value) {
                meta.length_ms = Some(ms);
            }
        }
        "offset" => {
            if let Ok(ms) = value.parse::<i64>() {
                meta.offset_ms = clamp_i32(ms);
            }
        }
        _ => {}
    }
}

fn clamp_i32(v: i64) -> i32 {
    i32::try_from(v).unwrap_or(if v < 0 { i32::MIN } else { i32::MAX })
}

/// Leading time tags of `line` and the text after them.
fn split_time_tags(line: &str) -> (Vec<u32>, &str) {
    let mut times = Vec::new();
    let mut rest = line;
    loop {
        let candidate = rest.trim_start();
        let Some(inner) = candidate.strip_prefix('[') else {
            break;
        };
        let Some(close) = inner.find(']') else {
            break;
        };
        let Some(t) = inner.get(..close).and_then(parse_time) else {
            break;
        };
        times.push(t);
        rest = inner.get(close + 1..).unwrap_or_default();
    }
    (times, rest)
}

/// Parses `mm:ss`, `mm:ss.f…` or `mm:ss:f…` (1–3 fraction digits are
/// tenths / centiseconds / milliseconds; extra digits are ignored).
fn parse_time(s: &str) -> Option<u32> {
    let s = s.trim();
    let (min, rest) = s.split_once(':')?;
    let (sec, frac) = match rest.find(['.', ':']) {
        Some(i) => (rest.get(..i)?, Some(rest.get(i + 1..)?)),
        None => (rest, None),
    };
    if !is_digits(min) || !is_digits(sec) || sec.len() > 2 {
        return None;
    }
    let frac_ms = match frac {
        None => 0,
        Some(f) if is_digits(f) => f
            .bytes()
            .take(3)
            .zip([100, 10, 1])
            .map(|(b, scale)| u32::from(b - b'0') * scale)
            .sum(),
        Some(_) => return None,
    };
    let minutes: u32 = min.parse().ok()?;
    let seconds: u32 = sec.parse().ok()?;
    minutes
        .checked_mul(60_000)?
        .checked_add(seconds * 1000)?
        .checked_add(frac_ms)
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Strips enhanced-LRC word tags from `src`; returns the trimmed text and the
/// word ranges. Text before the first word tag becomes a word at `line_time`.
fn parse_words(src: &str, line_time: u32) -> (String, Vec<Word>) {
    let mut raw = String::with_capacity(src.len());
    // (time, byte offset in `raw`) of each word tag.
    let mut marks: Vec<(u32, usize)> = Vec::new();
    let mut rest = src;
    while let Some(open) = rest.find('<') {
        raw.push_str(rest.get(..open).unwrap_or_default());
        let after = rest.get(open + 1..).unwrap_or_default();
        let tag = after
            .find('>')
            .and_then(|close| Some((close, parse_time(after.get(..close)?)?)));
        match tag {
            Some((close, t)) => {
                marks.push((t, raw.len()));
                rest = after.get(close + 1..).unwrap_or_default();
            }
            None => {
                // Not a time tag (e.g. "I <3 you"): keep the `<` as text.
                raw.push('<');
                rest = after;
            }
        }
    }
    raw.push_str(rest);

    let lead = raw.len() - raw.trim_start().len();
    let text = raw.trim().to_string();
    if marks.is_empty() {
        return (text, Vec::new());
    }
    let to_text = |pos: usize| pos.saturating_sub(lead).min(text.len());
    let mut words = Vec::with_capacity(marks.len() + 1);
    if let Some(&(_, first)) = marks.first() {
        push_word(&text, line_time, 0, to_text(first), &mut words);
    }
    for (i, &(t, start)) in marks.iter().enumerate() {
        let end = marks.get(i + 1).map_or(raw.len(), |&(_, next)| next);
        push_word(&text, t, to_text(start), to_text(end), &mut words);
    }
    (text, words)
}

/// Adds the word `text[start..end]` without surrounding whitespace, if any is left.
fn push_word(text: &str, time_ms: u32, start: usize, end: usize, words: &mut Vec<Word>) {
    let Some(seg) = text.get(start..end) else {
        return;
    };
    let trimmed = seg.trim_start();
    let s = start + (seg.len() - trimmed.len());
    let e = s + trimmed.trim_end().len();
    if s < e {
        words.push(Word {
            time_ms,
            start: s,
            end: e,
        });
    }
}

/// `mm:ss.xx`, or `mm:ss.xxx` when the milliseconds are not a multiple of 10.
fn format_time(ms: u32) -> String {
    let (minutes, seconds, millis) = (ms / 60_000, (ms / 1000) % 60, ms % 1000);
    if millis % 10 == 0 {
        format!("{minutes:02}:{seconds:02}.{:02}", millis / 10)
    } else {
        format!("{minutes:02}:{seconds:02}.{millis:03}")
    }
}

/// Line text with `<mm:ss.xx>` inserted at every word start.
fn text_with_word_tags(line: &LyricLine) -> String {
    let text = one_line(&line.text);
    let mut out = String::with_capacity(text.len() + line.words.len() * 11);
    let mut cursor = 0;
    for w in &line.words {
        let Some(chunk) = text.get(cursor..w.start) else {
            continue;
        };
        out.push_str(chunk);
        out.push('<');
        out.push_str(&format_time(w.time_ms));
        out.push('>');
        cursor = w.start;
    }
    out.push_str(text.get(cursor..).unwrap_or_default());
    out
}

/// Replaces line breaks so a value stays on one line (byte length unchanged).
fn one_line(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// README Ek B (`Harbour Lights.lrc`).
    const HARBOUR_LIGHTS: &str = "[ar:Northern Static]
[ti:Harbour Lights]
[al:Low Tide Radio]
[00:12.00]Salt on the window, the kettle’s low hum
[00:19.00]counting the ferries that never quite come
[00:27.00]the radio crackles a coastline away
[00:34.00]somebody’s weather, somebody’s day
[00:52.00]Harbour lights, harbour lights
[00:58.00]keep the long night company
[01:05.00]I’ve been leaving every night
[01:11.00]but the tide keeps finding me
[01:24.00]Rope on the bollard, a gull on the rail
[01:31.00]postcards I write but I never mail
[01:39.00]the late forecast reads like a prayer
[01:46.00]Dogger and Fisher, nobody there
[01:58.00]Harbour lights, harbour lights
[02:04.00]keep the long night company
[02:11.00]I’ve been leaving every night
[02:17.00]but the tide keeps finding me
[02:40.00]And if the fog comes in for good
[02:47.00]I’ll learn the foghorn’s name
[02:55.00]and answer every time it calls
[03:02.00]in a voice that sounds the same
[03:30.00]Harbour lights, harbour lights
[03:36.00]keep the long night company
[03:43.00]I’ve been leaving every night
[03:49.00]but the tide keeps finding me
[04:20.00](salt on the window)
[04:31.00](the kettle’s low hum)
";

    fn times(l: &Lyrics) -> Vec<Option<u32>> {
        l.lines.iter().map(|x| x.time_ms).collect()
    }

    fn texts(l: &Lyrics) -> Vec<&str> {
        l.lines.iter().map(|x| x.text.as_str()).collect()
    }

    fn word_texts(line: &LyricLine) -> Vec<&str> {
        line.words
            .iter()
            .map(|w| &line.text[w.start..w.end])
            .collect()
    }

    fn active_text(l: &Lyrics, pos: u32, offset: i32) -> Option<&str> {
        active_line(&l.lines, pos, offset).map(|i| l.lines[i].text.as_str())
    }

    #[test]
    fn readme_harbour_lights() {
        let l = parse(HARBOUR_LIGHTS);
        assert!(l.synced);
        assert_eq!(l.meta.artist.as_deref(), Some("Northern Static"));
        assert_eq!(l.meta.title.as_deref(), Some("Harbour Lights"));
        assert_eq!(l.meta.album.as_deref(), Some("Low Tide Radio"));
        assert_eq!(l.meta.offset_ms, 0);
        assert_eq!(l.lines.len(), 26);
        assert_eq!(l.lines[0].time_ms, Some(12_000));
        assert_eq!(l.lines[25].text, "(the kettle’s low hum)");
        // README: at 1:23 the active line is "but the tide keeps finding me".
        let i = active_line(&l.lines, 83_000, l.meta.offset_ms).unwrap();
        assert_eq!(i, 7);
        assert_eq!(l.lines[i].text, "but the tide keeps finding me");
    }

    #[test]
    fn active_line_boundaries() {
        let l = parse(HARBOUR_LIGHTS);
        assert_eq!(active_line(&l.lines, 0, 0), None);
        assert_eq!(active_line(&l.lines, 11_999, 0), None);
        assert_eq!(active_line(&l.lines, 12_000, 0), Some(0));
        assert_eq!(active_line(&l.lines, 18_999, 0), Some(0));
        assert_eq!(active_line(&l.lines, 19_000, 0), Some(1));
        assert_eq!(active_line(&l.lines, 84_000, 0), Some(8));
        assert_eq!(active_line(&l.lines, u32::MAX, 0), Some(25));
        assert_eq!(active_line(&[], 5_000, 0), None);
    }

    #[test]
    fn offset_positive_shows_lyrics_earlier() {
        let l = parse(HARBOUR_LIGHTS);
        // +1000 ms: the 1:24 line is already active at 1:23.
        assert_eq!(
            active_text(&l, 83_000, 1_000),
            Some("Rope on the bollard, a gull on the rail")
        );
        // −1000 ms: the 1:11 line only starts at 1:12.
        assert_eq!(
            active_text(&l, 71_500, -1_000),
            Some("I’ve been leaving every night")
        );
        assert_eq!(
            active_text(&l, 72_000, -1_000),
            Some("but the tide keeps finding me")
        );
        // Large negative offsets cannot underflow.
        assert_eq!(active_line(&l.lines, 0, i32::MIN), None);
        assert_eq!(active_line(&l.lines, u32::MAX, i32::MAX), Some(25));
    }

    #[test]
    fn file_offset_tag_is_parsed_and_applied_by_caller() {
        let l = parse("[offset:+500]\n[00:10.00]a\n[00:20.00]b\n");
        assert_eq!(l.meta.offset_ms, 500);
        assert_eq!(l.lines[1].time_ms, Some(20_000)); // stored unadjusted
        let user = 500;
        assert_eq!(active_text(&l, 19_000, l.meta.offset_ms + user), Some("b"));
        assert_eq!(active_text(&l, 18_999, l.meta.offset_ms + user), Some("a"));
    }

    #[test]
    fn offset_values() {
        for (tag, ms) in [
            ("[offset:+500]", 500),
            ("[offset:-250]", -250),
            ("[offset:300]", 300),
            ("[offset: +100 ]", 100),
            ("[OFFSET:-7]", -7),
            ("[offset:abc]", 0),
            ("[offset:]", 0),
            ("[offset:99999999999]", i32::MAX),
        ] {
            assert_eq!(parse(tag).meta.offset_ms, ms, "{tag}");
        }
    }

    #[test]
    fn time_tag_formats() {
        let l = parse(
            "[00:01]a\n[00:02.5]b\n[00:03.25]c\n[00:04.125]d\n[00:05:50]e\n[1:06.00]f\n\
             [120:00.00]g\n[00:07.12345]h\n[ 00:08.00 ]i\n",
        );
        assert_eq!(
            times(&l),
            [1_000, 2_500, 3_250, 4_125, 5_500, 7_123, 8_000, 66_000, 7_200_000].map(Some)
        );
        assert_eq!(texts(&l), ["a", "b", "c", "d", "e", "h", "i", "f", "g"]);
    }

    #[test]
    fn several_time_tags_on_one_line() {
        let l = parse("[00:10.00][00:40.00]Chorus\n[00:20.00]Verse\n[00:30.00] [00:50.00]Bridge\n");
        assert_eq!(
            times(&l),
            [10_000, 20_000, 30_000, 40_000, 50_000].map(Some)
        );
        assert_eq!(texts(&l), ["Chorus", "Verse", "Bridge", "Chorus", "Bridge"]);
    }

    #[test]
    fn sorting_is_stable() {
        let l = parse("[00:05.00]second\n[00:01.00]first\n[00:05.00]third\n");
        assert_eq!(texts(&l), ["first", "second", "third"]);
        // Equal times: the later line in the slice wins.
        assert_eq!(active_line(&l.lines, 5_000, 0), Some(2));
    }

    #[test]
    fn meta_tags() {
        let l = parse(
            "[AR: Halvard Trio ]\n[ti:Song [Live]]\n[al:Winter Sessions]\n[by:someone]\n\
             [length: 04:56]\n[re:tool][ve:1.0]\n[00:01.00]x\n",
        );
        assert_eq!(l.meta.artist.as_deref(), Some("Halvard Trio"));
        assert_eq!(l.meta.title.as_deref(), Some("Song [Live]"));
        assert_eq!(l.meta.album.as_deref(), Some("Winter Sessions"));
        assert_eq!(l.meta.length_ms, Some(296_000));
        assert_eq!(texts(&l), ["x"]);
        assert_eq!(parse("[length:03:25.50]").meta.length_ms, Some(205_500));
        assert_eq!(parse("[length:bad]").meta.length_ms, None);
        // An empty tag does not clear an earlier value.
        assert_eq!(parse("[ar:A]\n[ar:]").meta.artist.as_deref(), Some("A"));
        // Unterminated meta tag takes the rest of the line.
        assert_eq!(
            parse("[ti:Open ended").meta.title.as_deref(),
            Some("Open ended")
        );
    }

    #[test]
    fn blank_timestamped_lines_are_kept() {
        let l = parse("[00:10.00]one\n[00:15.00]\n[00:20.00]   \n[00:25.00]two\n");
        assert_eq!(texts(&l), ["one", "", "", "two"]);
        assert_eq!(times(&l), [10_000, 15_000, 20_000, 25_000].map(Some));
    }

    #[test]
    fn malformed_lines_are_ignored_in_synced_files() {
        let l = parse(
            "Harbour Lights\n[00:1x.00]bad seconds\n[00:12.00 missing bracket\n[ab:cd]x\n[]x\n\
             [-00:01.00]negative\n[00:123]three digit seconds\n[00:12.]empty fraction\n\
             [99999999999:00.00]overflow\n[00]no colon\n[:12]no minutes\n\n\
             [00:12.00]good\n<00:13.00>word only\n[00:14.00]also good\n",
        );
        assert!(l.synced);
        assert_eq!(texts(&l), ["good", "also good"]);
    }

    #[test]
    fn text_after_tags_may_contain_brackets() {
        let l = parse("[00:10.00][Chorus] Harbour lights\n[00:20.00]x [00:30.00] y\n");
        assert_eq!(texts(&l), ["[Chorus] Harbour lights", "x [00:30.00] y"]);
    }

    #[test]
    fn plain_text_lyrics() {
        let l =
            parse("\n\n[ar:Aster Lane]\nFirst line\n  indented  \n\n[Chorus: Someone]\nLast\n\n");
        assert!(!l.synced);
        assert_eq!(l.meta.artist.as_deref(), Some("Aster Lane"));
        assert_eq!(
            texts(&l),
            ["First line", "indented", "", "[Chorus: Someone]", "Last"]
        );
        assert!(l
            .lines
            .iter()
            .all(|x| x.time_ms.is_none() && x.words.is_empty()));
        assert_eq!(active_line(&l.lines, 10_000, 0), None);
        assert_eq!(parse(""), Lyrics::default());
        assert!(parse("\n \n").lines.is_empty());
    }

    #[test]
    fn bom_crlf_and_cr() {
        let crlf = format!("\u{feff}{}", HARBOUR_LIGHTS.replace('\n', "\r\n"));
        assert_eq!(parse(&crlf), parse(HARBOUR_LIGHTS));
        let cr = HARBOUR_LIGHTS.replace('\n', "\r");
        assert_eq!(parse(&cr), parse(HARBOUR_LIGHTS));
        let plain = parse("\u{feff}one\r\n\r\ntwo\r\n");
        assert_eq!(texts(&plain), ["one", "", "two"]);
        assert!(is_lrc(&crlf));
    }

    #[test]
    fn enhanced_word_times() {
        let l = parse("[00:12.00]<00:12.00>Salt <00:12.50>on <00:12.80>the <00:13.10>window\n");
        let line = &l.lines[0];
        assert_eq!(line.text, "Salt on the window");
        assert_eq!(word_texts(line), ["Salt", "on", "the", "window"]);
        assert_eq!(
            line.words.iter().map(|w| w.time_ms).collect::<Vec<_>>(),
            [12_000, 12_500, 12_800, 13_100]
        );
        assert_eq!(
            line.words[1],
            Word {
                time_ms: 12_500,
                start: 5,
                end: 7
            }
        );
        assert_eq!(active_word(line, 11_999, 0), None);
        assert_eq!(active_word(line, 12_000, 0), Some(0));
        assert_eq!(active_word(line, 12_799, 0), Some(1));
        assert_eq!(active_word(line, 12_800, 0), Some(2));
        assert_eq!(active_word(line, 60_000, 0), Some(3));
        // Offsets work like for lines.
        assert_eq!(active_word(line, 12_300, 200), Some(1));
        assert_eq!(active_word(line, 12_600, -200), Some(0));
    }

    #[test]
    fn enhanced_untagged_lead_and_end_marker() {
        let l = parse("[00:12.00]  Salt <00:12.50>on  the  <00:13.10>window <00:14.00>\n");
        let line = &l.lines[0];
        assert_eq!(line.text, "Salt on  the  window");
        assert_eq!(word_texts(line), ["Salt", "on  the", "window"]);
        assert_eq!(line.words[0].time_ms, 12_000);
    }

    #[test]
    fn enhanced_ms_and_non_tag_angles() {
        let l = parse("[00:01.00]I <3 you <00:02.345>so <bad> much\n");
        let line = &l.lines[0];
        assert_eq!(line.text, "I <3 you so <bad> much");
        assert_eq!(word_texts(line), ["I <3 you", "so <bad> much"]);
        assert_eq!(line.words[1].time_ms, 2_345);
    }

    #[test]
    fn enhanced_words_on_multi_tag_lines_and_unicode() {
        let l = parse("[00:01.00][00:09.00]<00:01.00>Çığ <00:01.50>düştü\n");
        assert_eq!(l.lines.len(), 2);
        for line in &l.lines {
            assert_eq!(word_texts(line), ["Çığ", "düştü"]);
        }
    }

    #[test]
    fn is_lrc_detection() {
        assert!(is_lrc(HARBOUR_LIGHTS));
        assert!(is_lrc("intro text\n  [01:02.03]line"));
        assert!(!is_lrc("Just some lyrics\nwithout tags"));
        assert!(!is_lrc("[ar:Someone]\n[ti:Title]\nplain"));
        assert!(!is_lrc("[00:1x]bad"));
        assert!(!is_lrc(""));
    }

    #[test]
    fn writer_meta_and_offset() {
        let l = parse(HARBOUR_LIGHTS);
        let s = to_lrc_string(&l, 0);
        assert!(s.starts_with(
            "[ar:Northern Static]\n[ti:Harbour Lights]\n[al:Low Tide Radio]\n[00:12.00]Salt"
        ));
        assert!(!s.contains("[offset:"));
        assert!(!s.contains('\r'));
        assert!(s.ends_with("[04:31.00](the kettle’s low hum)\n"));
        assert!(to_lrc_string(&l, 1500).contains("[al:Low Tide Radio]\n[offset:+1500]\n[00:12.00]"));
        assert!(to_lrc_string(&l, -500).contains("[offset:-500]\n"));
    }

    #[test]
    fn writer_length_and_times() {
        let mut l = Lyrics {
            meta: LrcMeta {
                length_ms: Some(296_000),
                ..LrcMeta::default()
            },
            lines: vec![
                LyricLine {
                    time_ms: Some(12_345),
                    text: "ms precision".into(),
                    words: Vec::new(),
                },
                LyricLine {
                    time_ms: Some(7_230_000),
                    text: "two hours".into(),
                    words: Vec::new(),
                },
            ],
            synced: true,
        };
        assert_eq!(
            to_lrc_string(&l, 0),
            "[length:04:56]\n[00:12.345]ms precision\n[120:30.00]two hours\n"
        );
        l.meta.length_ms = Some(205_510);
        assert!(to_lrc_string(&l, 0).starts_with("[length:03:25.51]\n"));
    }

    #[test]
    fn round_trip_synced() {
        let mut l = parse(HARBOUR_LIGHTS);
        l.meta.length_ms = Some(296_000);
        l.meta.offset_ms = -250;
        let s = to_lrc_string(&l, l.meta.offset_ms);
        assert_eq!(parse(&s), l);
    }

    #[test]
    fn round_trip_enhanced_and_blank() {
        let src = "[ti:T]\n[00:12.00]Salt <00:12.50>on <00:12.80>the\n[00:13.00]\n\
                   [00:14.00][00:20.00]<00:14.00>x <00:14.005>y\n[00:15.00]a <b> c\n";
        let l = parse(src);
        let again = parse(&to_lrc_string(&l, 0));
        assert_eq!(again, l);
        assert_eq!(word_texts(&again.lines[0]), ["Salt", "on", "the"]);
    }

    #[test]
    fn round_trip_plain() {
        let l = parse("[ar:Sela Moor]\nNorth facing\n\nTidewater\n");
        let s = to_lrc_string(&l, 0);
        assert_eq!(s, "[ar:Sela Moor]\nNorth facing\n\nTidewater\n");
        assert_eq!(parse(&s), l);
    }

    #[test]
    fn writer_keeps_values_on_one_line() {
        let l = Lyrics {
            meta: LrcMeta {
                title: Some("two\nlines".into()),
                ..LrcMeta::default()
            },
            lines: vec![LyricLine {
                time_ms: Some(1_000),
                text: "a\r\nb".into(),
                words: vec![Word {
                    time_ms: 1_000,
                    start: 99,
                    end: 100,
                }],
            }],
            synced: true,
        };
        assert_eq!(to_lrc_string(&l, 0), "[ti:two lines]\n[00:01.00]a  b\n");
    }
}

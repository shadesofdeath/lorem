//! Headphone correction profiles: AutoEQ / Equalizer APO `ParametricEQ.txt` files
//! and the AutoEQ index.
//!
//! * [`parse`] reads the parametric part of an Equalizer APO configuration (what
//!   AutoEQ publishes as `<headphone> ParametricEQ.txt`) into a [`Profile`]: the
//!   preamp, up to [`MAX_BANDS`] bands, and a [`Warning`] for each line it could not
//!   use. [`to_text`] writes the same format back.
//! * [`parse_index`] reads AutoEQ's `results/INDEX.md`, [`profile_url`] gives the raw
//!   GitHub URL of an entry's file, [`fetch_index`] and [`fetch_profile`] download
//!   them through [`Http`] (with timeouts and size limits), and [`search`] ranks the
//!   entries for what the user typed.
//!
//! Equalizer APO semantics the parser follows:
//!
//! * Lines are `Command: arguments`; `#` starts a comment; keywords and units are
//!   case-insensitive; units may be attached (`105Hz`, `-2.3dB`, `1.5kHz`). A decimal
//!   comma is accepted. In `Fc`, a separator three digits from the end of a number
//!   without an exponent is a thousands separator (`1,500` → 1500 Hz), and
//!   non-breaking spaces are dropped. `Preamp:` lines add up.
//! * `Filter[ N]: ON|OFF <type> …`; `OFF` filters are skipped with a warning.
//!   Types: `PK`/`PEQ`/`Modal` (peak; `Fc`, `Gain` and `Q` or `BW Oct` required),
//!   `LP`/`LPQ` and `HP`/`HPQ` (`Q` optional, default 1/√2), `BP` (default Q 1/√2),
//!   `NO` (default Q 30, clamped to 20), and the shelves `LSC`/`HSC` and `LS`/`HS`.
//!   `None` is skipped silently; `AP` (all-pass) and unknown types are skipped with a
//!   warning. The gain of pass, band-pass and notch filters is ignored. `BW Oct b`
//!   becomes `Q = 2^(b/2) / (2^b − 1)` (the analog relation; Equalizer APO warps the
//!   bandwidth slightly at high frequencies).
//! * Shelves: `LSC`/`HSC … Q q` are used as they are (`Fc` is the midpoint, which
//!   matches [`Band`]). Without a Q or slope, every shelf uses slope S = 0.9 at `Fc`. A
//!   slope written after the type (`LS 6dB`, `HSC 12 dB`) means S = dB/12. `LS`/`HS`
//!   with a Q or a slope take `Fc` as the corner frequency, which is converted to the
//!   midpoint: `S = 1 / ((1/Q² − 2) / (A + 1/A) + 1)` with `A = 10^(gain/40)`, then
//!   `f_mid = f_corner · 10^(±|gain| / (80·S))` (up for low shelves, down for high).
//!   A slope becomes the cookbook Q `1 / √((A + 1/A)(1/S − 1) + 2)`.
//! * `Channel:` selects channels. After a selection that does not include both left
//!   and right, filters and preamps are skipped with a warning until the next
//!   `Channel:` line. Other commands (`Device`, `Include`, `GraphicEQ`, `Convolution`,
//!   `Delay`, `Copy`, `Stage`, `If`, `Eval`, …) are ignored with a warning.
//! * Values outside the equalizer's ranges are clamped with a warning. A profile
//!   with more than [`MAX_BANDS`] filters keeps the first ones and warns once.

use crate::audio::dsp::peq::{
    Band, BandKind, PeqSettings, DEFAULT_Q, MAX_BANDS, MAX_FREQ_HZ, MAX_GAIN_DB, MAX_PREAMP_DB,
    MAX_Q, MIN_FREQ_HZ, MIN_Q,
};
use crate::build_info;
use crate::net::http::{self, Http, NetError, Request};
use crate::net::url;
use crate::util::text::{fold, natural_cmp};
use std::cmp::Reverse;
use std::fmt;
use std::fmt::Write as _;

/// AutoEQ's index of every result.
pub const INDEX_URL: &str =
    "https://raw.githubusercontent.com/jaakkopasanen/AutoEq/master/results/INDEX.md";
/// Folder the paths of the index are relative to.
pub const RESULTS_BASE: &str =
    "https://raw.githubusercontent.com/jaakkopasanen/AutoEq/master/results/";
/// Timeout of the index download (about 1 MB).
pub const INDEX_TIMEOUT_MS: u32 = 30_000;
/// Timeout of a profile download.
pub const PROFILE_TIMEOUT_MS: u32 = 10_000;
/// Largest index accepted (bytes).
pub const MAX_INDEX_BYTES: usize = 8 << 20;
/// Largest profile accepted (bytes).
pub const MAX_PROFILE_BYTES: usize = 64 << 10;

/// Shelf slope Equalizer APO uses when a shelf has neither Q nor slope.
const DEFAULT_SHELF_SLOPE: f64 = 0.9;
/// Default Q of Equalizer APO's notch filter.
const DEFAULT_NOTCH_Q: f64 = 30.0;

/// A headphone correction profile read from a `ParametricEQ.txt` file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Profile {
    /// Sum of the `Preamp:` lines (dB), clamped to ±24.
    pub preamp_db: f32,
    /// The filters, at most [`MAX_BANDS`], all enabled and within range.
    pub bands: Vec<Band>,
    /// Lines that were skipped or changed, in line order.
    pub warnings: Vec<Warning>,
}

impl Profile {
    /// The profile as enabled equalizer settings.
    pub fn to_settings(&self) -> PeqSettings {
        PeqSettings {
            enabled: true,
            preamp_db: self.preamp_db,
            bands: self.bands.clone(),
        }
    }

    /// The profile in `ParametricEQ.txt` form ([`to_text`]).
    pub fn to_text(&self) -> String {
        to_text(self.preamp_db, &self.bands)
    }
}

/// A line of a profile that was skipped or changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    /// 1-based line number.
    pub line: usize,
    pub kind: WarningKind,
}

/// What happened to a line (see [`Warning`]). The English [`fmt::Display`] texts
/// are for logs; the interface should map the kinds to localized strings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WarningKind {
    /// A filter switched off (`OFF`): skipped.
    FilterOff,
    /// A filter type this equalizer does not have (the type as written): skipped.
    UnsupportedFilter(String),
    /// A filter whose values could not be read: skipped.
    InvalidFilter,
    /// A preamp whose value could not be read: skipped.
    InvalidPreamp,
    /// A command other than `Preamp`, `Filter` and `Channel` (as written): ignored.
    UnsupportedCommand(String),
    /// A filter or preamp for only some channels (after `Channel:`): skipped.
    ChannelSpecific,
    /// A line that is not a command: ignored.
    Unrecognized,
    /// A value outside the equalizer's range: clamped.
    Clamped,
    /// More than [`MAX_BANDS`] filters: this one and the `dropped − 1` after it are
    /// dropped.
    TooManyFilters { dropped: usize },
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: ", self.line)?;
        match &self.kind {
            WarningKind::FilterOff => f.write_str("filter switched off, skipped"),
            WarningKind::UnsupportedFilter(t) => {
                write!(f, "filter type {t} is not supported, skipped")
            }
            WarningKind::InvalidFilter => f.write_str("filter could not be read, skipped"),
            WarningKind::InvalidPreamp => f.write_str("preamp could not be read, skipped"),
            WarningKind::UnsupportedCommand(c) => write!(f, "{c} is not supported, ignored"),
            WarningKind::ChannelSpecific => f.write_str("applies to some channels only, skipped"),
            WarningKind::Unrecognized => f.write_str("not a command, ignored"),
            WarningKind::Clamped => f.write_str("value out of range, clamped"),
            WarningKind::TooManyFilters { dropped } => {
                write!(f, "more than {MAX_BANDS} filters, {dropped} dropped")
            }
        }
    }
}

/// Reads a `ParametricEQ.txt` / Equalizer APO configuration (see the module docs).
/// Never fails: whatever cannot be used is reported in [`Profile::warnings`].
pub fn parse(text: &str) -> Profile {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut preamp = 0.0f64;
    let mut preamp_line = 0;
    let mut bands: Vec<(usize, Band)> = Vec::new();
    let mut warnings = Vec::new();
    let mut stereo = true;
    for (i, raw) in text.lines().enumerate() {
        let line_no = i + 1;
        let mut warn = |kind: WarningKind| {
            warnings.push(Warning {
                line: line_no,
                kind,
            })
        };
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let Some((command, rest)) = line.split_once(':') else {
            warn(WarningKind::Unrecognized);
            continue;
        };
        let command = command.trim();
        if command.eq_ignore_ascii_case("preamp") {
            if !stereo {
                warn(WarningKind::ChannelSpecific);
            } else if let Some(db) = parse_preamp(rest) {
                preamp += db;
                preamp_line = line_no;
            } else {
                warn(WarningKind::InvalidPreamp);
            }
        } else if is_filter_command(command) {
            if !stereo {
                warn(WarningKind::ChannelSpecific);
                continue;
            }
            match parse_filter(rest) {
                FilterLine::Band { band, clamped } => {
                    if clamped {
                        warn(WarningKind::Clamped);
                    }
                    bands.push((line_no, band));
                }
                FilterLine::Off => warn(WarningKind::FilterOff),
                FilterLine::Nothing => {}
                FilterLine::Unsupported(t) => warn(WarningKind::UnsupportedFilter(t)),
                FilterLine::Invalid => warn(WarningKind::InvalidFilter),
            }
        } else if command.eq_ignore_ascii_case("channel") {
            stereo = selects_stereo(rest);
        } else {
            warn(WarningKind::UnsupportedCommand(command.to_string()));
        }
    }
    let (preamp, clamped) = clamp(preamp, -MAX_PREAMP_DB, MAX_PREAMP_DB);
    if clamped {
        warnings.push(Warning {
            line: preamp_line,
            kind: WarningKind::Clamped,
        });
    }
    if let Some(&(line, _)) = bands.get(MAX_BANDS) {
        warnings.push(Warning {
            line,
            kind: WarningKind::TooManyFilters {
                dropped: bands.len() - MAX_BANDS,
            },
        });
        bands.truncate(MAX_BANDS);
    }
    warnings.sort_by_key(|w| w.line);
    Profile {
        preamp_db: preamp,
        bands: bands.into_iter().map(|(_, b)| b).collect(),
        warnings,
    }
}

/// [`parse`] for raw file contents: UTF-8 (with or without a BOM) or UTF-16 with a
/// BOM; invalid sequences are replaced.
pub fn parse_bytes(bytes: &[u8]) -> Profile {
    parse(&decode_text(bytes))
}

/// Writes `preamp_db` and `bands` as a `ParametricEQ.txt` file that Equalizer APO
/// and [`parse`] read back to the same values: `Preamp: X dB`, then one
/// `Filter N: ON|OFF …` line per band (`PK`, `LSC`, `HSC`, `LPQ`, `HPQ`, `BP`, `NO`).
/// Values are clamped first and written in their shortest exact form. Disabled
/// bands are written as `OFF` (which [`parse`] skips).
pub fn to_text(preamp_db: f32, bands: &[Band]) -> String {
    let preamp = if preamp_db.is_finite() {
        preamp_db.clamp(-MAX_PREAMP_DB, MAX_PREAMP_DB)
    } else {
        0.0
    };
    let mut out = format!("Preamp: {} dB\n", number(preamp));
    for (i, band) in bands.iter().enumerate() {
        let b = band.sanitized();
        let state = if b.enabled { "ON" } else { "OFF" };
        let fc = frequency(b.freq_hz);
        let (gain, q) = (number(b.gain_db), number(b.q));
        let filter = match b.kind {
            BandKind::Peak => format!("PK Fc {fc} Hz Gain {gain} dB Q {q}"),
            BandKind::LowShelf => format!("LSC Fc {fc} Hz Gain {gain} dB Q {q}"),
            BandKind::HighShelf => format!("HSC Fc {fc} Hz Gain {gain} dB Q {q}"),
            BandKind::LowPass => format!("LPQ Fc {fc} Hz Q {q}"),
            BandKind::HighPass => format!("HPQ Fc {fc} Hz Q {q}"),
            BandKind::BandPass => format!("BP Fc {fc} Hz Q {q}"),
            BandKind::Notch => format!("NO Fc {fc} Hz Q {q}"),
        };
        let _ = writeln!(out, "Filter {}: {state} {filter}", i + 1);
    }
    out
}

/// One entry of AutoEQ's `results/INDEX.md`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    /// Headphone name as listed.
    pub name: String,
    /// Who measured it: the first folder (`oratory1990`, `crinacle`, `Rtings`, …).
    pub source: String,
    /// `over-ear`, `in-ear` or `earbud` (or the whole folder name if it is none of
    /// these).
    pub form: String,
    /// Measurement rig named in the folder (`GRAS 43AG-7`, `711`, …); empty if none.
    pub rig: String,
    /// Folder of the result under `results/`, decoded: source, form folder and
    /// headphone folder joined by `/`.
    pub path: String,
}

/// Reads AutoEQ's `results/INDEX.md`: every list item of the form
/// `- [Name](./source/form/Name%20Folder) by source[ on rig]`. Other lines and
/// malformed items are skipped.
pub fn parse_index(text: &str) -> Vec<IndexEntry> {
    text.lines().filter_map(parse_index_line).collect()
}

/// Raw GitHub URL of an entry's `<folder> ParametricEQ.txt`, every path segment
/// percent-encoded.
pub fn profile_url(entry: &IndexEntry) -> String {
    let mut out = String::from(RESULTS_BASE);
    let mut folder = "";
    for segment in entry.path.split('/').filter(|s| !s.is_empty()) {
        out.push_str(&url::encode(segment));
        out.push('/');
        folder = segment;
    }
    out.push_str(&url::encode(&format!("{folder} ParametricEQ.txt")));
    out
}

/// Failure of an AutoEQ download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoEqError {
    Net(NetError),
    /// HTTP 404: the file is not (or no longer) there.
    NotFound,
    /// Another unexpected HTTP status.
    Status(u16),
    /// The response is larger than `limit` bytes.
    TooLarge {
        limit: usize,
    },
    /// The response is not an index or a profile.
    Invalid(String),
}

impl fmt::Display for AutoEqError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AutoEqError::Net(e) => write!(f, "AutoEQ download: {e}"),
            AutoEqError::NotFound => f.write_str("AutoEQ file not found"),
            AutoEqError::Status(status) => write!(f, "AutoEQ download returned HTTP {status}"),
            AutoEqError::TooLarge { limit } => {
                write!(f, "AutoEQ file larger than {limit} bytes")
            }
            AutoEqError::Invalid(msg) => write!(f, "invalid AutoEQ data: {msg}"),
        }
    }
}

impl std::error::Error for AutoEqError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            AutoEqError::Net(e) => Some(e),
            _ => None,
        }
    }
}

impl From<NetError> for AutoEqError {
    fn from(e: NetError) -> Self {
        AutoEqError::Net(e)
    }
}

/// Downloads `results/INDEX.md` as text (to cache it); fails unless it has at
/// least one entry. Blocking: call it off the UI and audio threads.
pub fn fetch_index_text(http: &dyn Http) -> Result<String, AutoEqError> {
    let text = get_text(http, INDEX_URL, INDEX_TIMEOUT_MS, MAX_INDEX_BYTES)?;
    if text.lines().any(|l| parse_index_line(l).is_some()) {
        Ok(text)
    } else {
        Err(AutoEqError::Invalid("no entries in the index".into()))
    }
}

/// Downloads and parses the index ([`fetch_index_text`] + [`parse_index`]).
pub fn fetch_index(http: &dyn Http) -> Result<Vec<IndexEntry>, AutoEqError> {
    Ok(parse_index(&fetch_index_text(http)?))
}

/// Downloads and parses an entry's `ParametricEQ.txt`; fails if it has no usable
/// filter (e.g. an HTML error page). Blocking.
pub fn fetch_profile(http: &dyn Http, entry: &IndexEntry) -> Result<Profile, AutoEqError> {
    let text = get_text(
        http,
        &profile_url(entry),
        PROFILE_TIMEOUT_MS,
        MAX_PROFILE_BYTES,
    )?;
    let profile = parse(&text);
    if profile.bands.is_empty() {
        return Err(AutoEqError::Invalid("no filters in the profile".into()));
    }
    Ok(profile)
}

/// Indices of the entries matching `query`, best first, at most `limit`.
///
/// Matching ignores case and diacritics, and splits words into letter and digit
/// runs ("hd650" → "hd", "650"). Every query word must match a word of the name
/// (exactly, as a prefix, or, from three characters, inside it), or else exactly or
/// as a prefix a word of the source, form or rig. Exact matches rank above prefix
/// matches, and both rank above substring matches. Matches in query order, the whole query inside the
/// name ("hd650" in "HD 650") and a matching first word (the brand) rank higher;
/// every unmatched word of the name costs a little. Ties go to the more
/// established sources (oratory1990, crinacle, Rtings, Innerfidelity, …), then to
/// the natural order of the names. An empty query matches nothing.
pub fn search(entries: &[IndexEntry], query: &str, limit: usize) -> Vec<usize> {
    let query = words(query);
    if query.is_empty() || limit == 0 {
        return Vec::new();
    }
    let compact: String = query.concat();
    let mut hits: Vec<(i32, usize, &IndexEntry)> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| score(e, &query, &compact).map(|s| (s, i, e)))
        .collect();
    hits.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| source_rank(&a.2.source).cmp(&source_rank(&b.2.source)))
            .then_with(|| natural_cmp(&a.2.name, &b.2.name))
            .then_with(|| a.1.cmp(&b.1))
    });
    hits.into_iter().take(limit).map(|(_, i, _)| i).collect()
}

/// Sources in the order [`search`] prefers them on ties.
const SOURCE_ORDER: [&str; 6] = [
    "oratory1990",
    "crinacle",
    "rtings",
    "innerfidelity",
    "hypethesonics",
    "headphone.com legacy",
];

// Scores of a query word against a word of the name.
const EXACT: i32 = 30;
const PREFIX: i32 = 20;
const INSIDE: i32 = 10;
/// A query word found only in the source, form or rig.
const ELSEWHERE: i32 = 5;
const IN_ORDER: i32 = 10;
const WHOLE_QUERY: i32 = 10;
const FIRST_WORD: i32 = 5;
const UNMATCHED_WORD: i32 = 1;

fn score(entry: &IndexEntry, query: &[String], compact: &str) -> Option<i32> {
    let name = words(&entry.name);
    let mut used = vec![false; name.len()];
    let mut positions = Vec::with_capacity(query.len());
    let mut total = 0;
    for q in query {
        let best = name
            .iter()
            .enumerate()
            .filter_map(|(i, w)| word_score(q, w).map(|s| (s, i)))
            .max_by_key(|&(s, i)| (s, Reverse(i)));
        if let Some((s, i)) = best {
            total += s;
            positions.push(i);
            if let Some(u) = used.get_mut(i) {
                *u = true;
            }
            continue;
        }
        let elsewhere = [&entry.source, &entry.form, &entry.rig]
            .into_iter()
            .flat_map(|field| words(field))
            .any(|w| word_score(q, &w).is_some_and(|s| s >= PREFIX));
        if !elsewhere {
            return None;
        }
        total += ELSEWHERE;
    }
    if positions.len() == query.len() && positions.windows(2).all(|w| w[0] < w[1]) {
        total += IN_ORDER;
    }
    if name.concat().contains(compact) {
        total += WHOLE_QUERY;
    }
    if let (Some(q), Some(n)) = (query.first(), name.first()) {
        if word_score(q, n).is_some_and(|s| s >= PREFIX) {
            total += FIRST_WORD;
        }
    }
    let unmatched = used.iter().filter(|u| !**u).count();
    Some(total - UNMATCHED_WORD * i32::try_from(unmatched).unwrap_or(i32::MAX / 2))
}

fn word_score(query: &str, word: &str) -> Option<i32> {
    if word == query {
        Some(EXACT)
    } else if word.starts_with(query) {
        Some(PREFIX)
    } else if query.chars().count() >= 3 && word.contains(query) {
        Some(INSIDE)
    } else {
        None
    }
}

fn source_rank(source: &str) -> usize {
    let source = source.to_ascii_lowercase();
    SOURCE_ORDER
        .iter()
        .position(|s| *s == source)
        .unwrap_or(SOURCE_ORDER.len())
}

/// Search words: case and diacritics folded, split into runs of letters and runs
/// of digits.
fn words(s: &str) -> Vec<String> {
    let mut plain = String::with_capacity(s.len());
    for c in fold(s).chars() {
        match base_letters(c) {
            Some(base) => plain.push_str(base),
            None => plain.push(c),
        }
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_digits = false;
    for c in plain.chars() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        let digit = c.is_ascii_digit();
        if !cur.is_empty() && digit != cur_digits {
            out.push(std::mem::take(&mut cur));
        }
        cur_digits = digit;
        cur.push(c);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Base letters of common lowercase Latin letters with diacritics.
fn base_letters(c: char) -> Option<&'static str> {
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
        'æ' => "ae",
        'ç' | 'ć' | 'č' => "c",
        'ď' | 'đ' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => "e",
        'ğ' => "g",
        'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' => "i",
        'ł' => "l",
        'ñ' | 'ń' | 'ň' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => "o",
        'œ' => "oe",
        'ř' => "r",
        'ś' | 'š' | 'ş' => "s",
        'ß' => "ss",
        'ť' | 'ţ' => "t",
        'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' => "u",
        'ý' | 'ÿ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        _ => return None,
    })
}

fn get_text(
    http: &dyn Http,
    url: &str,
    timeout_ms: u32,
    limit: usize,
) -> Result<String, AutoEqError> {
    let req = Request::get(url)
        .header("User-Agent", &build_info::user_agent())
        .timeout(timeout_ms);
    let resp = http::fetch(http, &req)?;
    match resp.status {
        200..=299 => {}
        404 => return Err(AutoEqError::NotFound),
        status => return Err(AutoEqError::Status(status)),
    }
    if resp.body.len() > limit {
        return Err(AutoEqError::TooLarge { limit });
    }
    Ok(resp.text())
}

fn parse_index_line(line: &str) -> Option<IndexEntry> {
    let rest = line.trim().strip_prefix(['-', '*', '+'])?.trim_start();
    let rest = rest.strip_prefix('[')?;
    let (name, rest) = rest.split_once("](")?;
    let dest = match rest.find(") by ") {
        Some(end) => rest.get(..end)?,
        None => rest.get(..rest.rfind(')')?)?,
    };
    let mut path = dest.trim();
    if let Some(i) = path.find("/results/") {
        path = path.get(i + "/results/".len()..)?;
    }
    let path = path.trim_start_matches("./").trim_start_matches('/');
    let segments: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .map(percent_decode)
        .collect();
    let name = name.trim();
    if segments.len() < 2 || name.is_empty() {
        return None;
    }
    let source = segments.first()?.clone();
    let form_folder = match segments.len() {
        0..=2 => "",
        n => segments.get(n - 2).map_or("", String::as_str),
    };
    let (form, rig) = split_form(form_folder);
    Some(IndexEntry {
        name: name.to_string(),
        source,
        form,
        rig,
        path: segments.join("/"),
    })
}

/// `"GRAS 43AG-7 over-ear"` → (`over-ear`, `GRAS 43AG-7`).
fn split_form(folder: &str) -> (String, String) {
    for form in ["over-ear", "in-ear", "earbud"] {
        if folder == form {
            return (form.to_string(), String::new());
        }
        if let Some(rig) = folder.strip_suffix(form) {
            if rig.ends_with(' ') {
                return (form.to_string(), rig.trim().to_string());
            }
        }
    }
    (folder.to_string(), String::new())
}

/// Decodes `%XX` escapes (UTF-8, invalid sequences replaced); a `%` that does not
/// start an escape is kept.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        let hex = |j: usize| bytes.get(j).and_then(|&h| (h as char).to_digit(16));
        match (b, hex(i + 1), hex(i + 2)) {
            (b'%', Some(hi), Some(lo)) => {
                // Two hex digits: the value fits a byte.
                out.push((hi * 16 + lo) as u8);
                i += 3;
            }
            _ => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// UTF-8 (BOM optional) or UTF-16 LE/BE with a BOM.
fn decode_text(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], le: bool| {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|p| match p {
                [a, b] if le => u16::from_le_bytes([*a, *b]),
                [a, b] => u16::from_be_bytes([*a, *b]),
                _ => 0xFFFD,
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        utf16(rest, true)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        utf16(rest, false)
    } else {
        let rest = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        String::from_utf8_lossy(rest).into_owned()
    }
}

enum FilterLine {
    Band {
        band: Band,
        clamped: bool,
    },
    Off,
    /// Filter type `None`.
    Nothing,
    Unsupported(String),
    Invalid,
}

#[derive(Clone, Copy)]
enum FilterType {
    Peak,
    LowPass,
    HighPass,
    BandPass,
    Notch,
    /// `centre`: `LSC`/`HSC` (Fc is the midpoint even with a Q or slope).
    Shelf {
        high: bool,
        centre: bool,
    },
}

#[derive(Default)]
struct Params {
    fc: Option<f64>,
    gain: Option<f64>,
    q: Option<f64>,
    bw: Option<f64>,
}

/// `Filter`, `Filter 3`, `Filter12`.
fn is_filter_command(command: &str) -> bool {
    command
        .get(..6)
        .is_some_and(|head| head.eq_ignore_ascii_case("filter"))
        && command
            .get(6..)
            .is_some_and(|n| n.trim().chars().all(|c| c.is_ascii_digit()))
}

/// `Channel: L R` / `all` / `1 2 3`: true when left and right are both selected.
fn selects_stereo(rest: &str) -> bool {
    let tokens: Vec<String> = rest
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();
    if tokens.is_empty() || tokens.iter().any(|t| t == "ALL") {
        return true;
    }
    let has = |a: &str, b: &str| tokens.iter().any(|t| t == a || t == b);
    has("L", "1") && has("R", "2")
}

fn parse_preamp(rest: &str) -> Option<f64> {
    let mut t = Tokens::new(rest);
    let db = t.value(&[("db", 1.0)], false)?;
    t.is_done().then_some(db)
}

fn parse_filter(rest: &str) -> FilterLine {
    let rest = drop_digit_group_spaces(rest);
    let mut t = Tokens::new(&rest);
    match t.token() {
        Some(s) if s.eq_ignore_ascii_case("on") => {}
        Some(s) if s.eq_ignore_ascii_case("off") => return FilterLine::Off,
        _ => return FilterLine::Invalid,
    }
    let Some(name) = t.token() else {
        return FilterLine::Invalid;
    };
    let ty = match name.to_ascii_uppercase().as_str() {
        "PK" | "PEQ" | "MODAL" => FilterType::Peak,
        "LP" | "LPQ" => FilterType::LowPass,
        "HP" | "HPQ" => FilterType::HighPass,
        "BP" => FilterType::BandPass,
        "NO" => FilterType::Notch,
        "LS" => FilterType::Shelf {
            high: false,
            centre: false,
        },
        "LSC" => FilterType::Shelf {
            high: false,
            centre: true,
        },
        "HS" => FilterType::Shelf {
            high: true,
            centre: false,
        },
        "HSC" => FilterType::Shelf {
            high: true,
            centre: true,
        },
        "NONE" => return FilterLine::Nothing,
        _ => return FilterLine::Unsupported(name.to_string()),
    };
    let slope_db = match ty {
        FilterType::Shelf { .. } => t.slope(),
        _ => None,
    };
    let Some(p) = t.params() else {
        return FilterLine::Invalid;
    };
    build_band(ty, &p, slope_db).map_or(FilterLine::Invalid, |(band, clamped)| FilterLine::Band {
        band,
        clamped,
    })
}

/// The band for a parsed filter line (clamped to the equalizer's ranges, with a
/// flag when something was clamped); `None` when a required value is missing or
/// invalid.
fn build_band(ty: FilterType, p: &Params, slope_db: Option<f64>) -> Option<(Band, bool)> {
    let fc = p.fc.filter(|f| *f > 0.0)?;
    let q = match p.q {
        Some(q) if q > 0.0 => Some(q),
        Some(_) => return None,
        None => None,
    };
    let bw_q = match p.bw {
        Some(bw) if bw > 0.0 => Some(bw_to_q(bw)),
        Some(_) => return None,
        None => None,
    };
    let (kind, freq, gain, q) = match ty {
        FilterType::Peak => (BandKind::Peak, fc, p.gain?, q.or(bw_q)?),
        FilterType::LowPass => (
            BandKind::LowPass,
            fc,
            0.0,
            q.unwrap_or(f64::from(DEFAULT_Q)),
        ),
        FilterType::HighPass => (
            BandKind::HighPass,
            fc,
            0.0,
            q.unwrap_or(f64::from(DEFAULT_Q)),
        ),
        FilterType::BandPass => (
            BandKind::BandPass,
            fc,
            0.0,
            q.or(bw_q).unwrap_or(f64::from(DEFAULT_Q)),
        ),
        FilterType::Notch => (
            BandKind::Notch,
            fc,
            0.0,
            q.or(bw_q).unwrap_or(DEFAULT_NOTCH_Q),
        ),
        FilterType::Shelf { high, centre } => {
            let gain = p.gain?;
            let (freq, q) = shelf(high, centre, fc, gain, q, slope_db)?;
            let kind = if high {
                BandKind::HighShelf
            } else {
                BandKind::LowShelf
            };
            (kind, freq, gain, q)
        }
    };
    let (freq, c1) = clamp(freq, MIN_FREQ_HZ, MAX_FREQ_HZ);
    let (gain, c2) = clamp(gain, -MAX_GAIN_DB, MAX_GAIN_DB);
    let (q, c3) = clamp(q, MIN_Q, MAX_Q);
    let band = Band::new(kind, freq, gain, q).sanitized();
    Some((band, c1 || c2 || c3))
}

/// Midpoint frequency and cookbook Q of an Equalizer APO shelf (see the module docs).
fn shelf(
    high: bool,
    centre: bool,
    fc: f64,
    gain: f64,
    q: Option<f64>,
    slope_db: Option<f64>,
) -> Option<(f64, f64)> {
    let a = 10f64.powf(gain / 40.0);
    let sum = a + 1.0 / a;
    let midpoint = |s: f64| {
        let factor = 10f64.powf(gain.abs() / (80.0 * s));
        if high {
            fc / factor
        } else {
            fc * factor
        }
    };
    match (q, slope_db) {
        (Some(q), _) if centre => Some((fc, q)),
        (Some(q), _) => {
            let s = 1.0 / ((1.0 / (q * q) - 2.0) / sum + 1.0);
            (s > 0.0 && s.is_finite()).then(|| (midpoint(s), q))
        }
        (None, Some(db)) => {
            let s = db / 12.0;
            if s <= 0.0 || !s.is_finite() {
                return None;
            }
            let f = if centre { fc } else { midpoint(s) };
            Some((f, slope_to_q(sum, s)))
        }
        (None, None) => Some((fc, slope_to_q(sum, DEFAULT_SHELF_SLOPE))),
    }
}

/// Cookbook Q of shelf slope `s` (`sum` = A + 1/A); a slope too steep for the gain
/// gives a huge Q (clamped later).
fn slope_to_q(sum: f64, s: f64) -> f64 {
    let r = sum * (1.0 / s - 1.0) + 2.0;
    if r > 1e-12 {
        1.0 / r.sqrt()
    } else {
        1e6
    }
}

/// Q of a bandwidth in octaves (analog relation).
fn bw_to_q(bw: f64) -> f64 {
    let p = bw.exp2();
    p.sqrt() / (p - 1.0)
}

/// `v` as `f32` clamped to `lo..=hi` (the values a [`Band`] stores), and whether it
/// had to be.
fn clamp(v: f64, lo: f32, hi: f32) -> (f32, bool) {
    // `as` rounds to the nearest `f32` and saturates to ±infinity, which clamps.
    let v = v as f32;
    let c = v.clamp(lo, hi);
    (c, c != v)
}

/// Removes non-breaking spaces between digits (thousands separators: `1 500`), which
/// would otherwise split a number in two.
fn drop_digit_group_spaces(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let digit_at = |i: Option<usize>| {
        i.and_then(|i| chars.get(i))
            .is_some_and(char::is_ascii_digit)
    };
    chars
        .iter()
        .enumerate()
        .filter(|&(i, c)| {
            !(matches!(c, '\u{a0}' | '\u{202f}')
                && digit_at(i.checked_sub(1))
                && digit_at(Some(i + 1)))
        })
        .map(|(_, c)| *c)
        .collect()
}

/// A number written with a decimal point or comma (no thousands separators).
fn parse_number(s: &str) -> Option<f64> {
    let v: f64 = s.trim().replace(',', ".").parse().ok()?;
    v.is_finite().then_some(v)
}

/// [`parse_number`] for `Fc`, with Equalizer APO's thousands separator: a point or
/// comma three digits from the end of a number without an exponent multiplies it
/// by 1000.
fn parse_frequency(s: &str) -> Option<f64> {
    let s = s.replace(',', ".");
    let v = parse_number(&s)?;
    let thousands = !s.contains(['e', 'E']) && s.chars().rev().nth(3) == Some('.');
    Some(if thousands { v * 1000.0 } else { v })
}

/// Shortest exact form of `v` (`-0` written as `0`).
fn number(v: f32) -> String {
    if v == 0.0 {
        "0".to_string()
    } else {
        v.to_string()
    }
}

/// [`number`] for `Fc`: exactly three decimals get a fourth digit, so that
/// Equalizer APO does not read the point as a thousands separator.
fn frequency(v: f32) -> String {
    let mut s = number(v);
    if s.split_once('.').is_some_and(|(_, frac)| frac.len() == 3) {
        s.push('0');
    }
    s
}

/// Whitespace-separated tokens of a command's arguments.
struct Tokens<'a> {
    items: std::iter::Peekable<std::str::SplitWhitespace<'a>>,
}

impl<'a> Tokens<'a> {
    fn new(s: &'a str) -> Tokens<'a> {
        Tokens {
            items: s.split_whitespace().peekable(),
        }
    }

    fn token(&mut self) -> Option<&'a str> {
        self.items.next()
    }

    fn is_done(&mut self) -> bool {
        self.items.peek().is_none()
    }

    /// A number with an optional unit from `units` (lowercase name, multiplier),
    /// attached (`105Hz`) or as the next token (`105 Hz`).
    fn value(&mut self, units: &[(&str, f64)], frequency: bool) -> Option<f64> {
        let token = self.items.next()?;
        let split = token
            .char_indices()
            .find(|&(_, c)| c.is_alphabetic() && !matches!(c, 'e' | 'E'))
            .map_or(token.len(), |(i, _)| i);
        let (num, mut unit) = (token.get(..split)?, token.get(split..)?);
        let mut v = if frequency {
            parse_frequency(num)?
        } else {
            parse_number(num)?
        };
        if unit.is_empty() {
            let next = self.items.peek().copied();
            if let Some(next) =
                next.filter(|n| units.iter().any(|(u, _)| n.eq_ignore_ascii_case(u)))
            {
                unit = next;
                self.items.next();
            }
        }
        if !unit.is_empty() {
            let (_, m) = units.iter().find(|(u, _)| unit.eq_ignore_ascii_case(u))?;
            v *= m;
        }
        Some(v)
    }

    /// A shelf slope right after the type: `6dB`, `6 dB` or `6`.
    fn slope(&mut self) -> Option<f64> {
        let token = *self.items.peek()?;
        let lower = token.to_ascii_lowercase();
        let (num, attached) = match lower.strip_suffix("db") {
            Some(num) => (num.to_string(), true),
            None => (lower, false),
        };
        let v = parse_number(&num)?;
        self.items.next();
        if !attached
            && self
                .items
                .peek()
                .is_some_and(|t| t.eq_ignore_ascii_case("db"))
        {
            self.items.next();
        }
        Some(v)
    }

    /// `Fc`, `Gain`, `Q` and `BW [Oct]` pairs until the end; `None` on anything else.
    fn params(&mut self) -> Option<Params> {
        let mut p = Params::default();
        while let Some(key) = self.token() {
            if key.eq_ignore_ascii_case("fc") {
                p.fc = Some(self.value(&[("hz", 1.0), ("khz", 1000.0)], true)?);
            } else if key.eq_ignore_ascii_case("gain") {
                p.gain = Some(self.value(&[("db", 1.0)], false)?);
            } else if key.eq_ignore_ascii_case("q") {
                p.q = Some(self.value(&[], false)?);
            } else if key.eq_ignore_ascii_case("bw") {
                if self
                    .items
                    .peek()
                    .is_some_and(|t| t.eq_ignore_ascii_case("oct"))
                {
                    self.items.next();
                }
                p.bw = Some(self.value(&[("oct", 1.0)], false)?);
            } else {
                return None;
            }
        }
        Some(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::http::MockHttp;

    /// oratory1990's Sennheiser HD 650 result, as AutoEQ publishes it.
    const HD650: &str = "Preamp: -6.1 dB
Filter 1: ON LSC Fc 105 Hz Gain 6.4 dB Q 0.70
Filter 2: ON PK Fc 8800 Hz Gain 5.1 dB Q 1.42
Filter 3: ON PK Fc 118 Hz Gain -3.1 dB Q 0.50
Filter 4: ON PK Fc 37 Hz Gain 0.7 dB Q 3.96
Filter 5: ON PK Fc 3169 Hz Gain -1.7 dB Q 3.89
Filter 6: ON HSC Fc 10000 Hz Gain -2.1 dB Q 0.70
Filter 7: ON PK Fc 1227 Hz Gain -1.2 dB Q 2.53
Filter 8: ON PK Fc 2055 Hz Gain 1.2 dB Q 3.23
Filter 9: ON PK Fc 587 Hz Gain 0.4 dB Q 1.19
Filter 10: ON PK Fc 5332 Hz Gain -1.1 dB Q 5.75
";

    /// The first lines of other real results (Rtings, HypetheSonics).
    const AIRPODS: &str = "Preamp: -3.9 dB\nFilter 1: ON LSC Fc 105 Hz Gain 3.2 dB Q 0.70\n";
    const AFUL: &str = "Preamp: -4.5 dB\r\nFilter 1: ON LSC Fc 105 Hz Gain -2.5 dB Q 0.70\r\n";

    /// Hand-written Equalizer APO configuration with every syntax the parser knows.
    const VARIANTS: &str = "\u{feff}# Exported by hand\r
Preamp: -3,5 dB\r
Preamp: -1 dB   # a second preamp adds up\r
\r
Filter 1: ON PK Fc 1,500 Hz Gain -2,5 dB Q 1,41\r
Filter 2: OFF PK Fc 200 Hz Gain 3 dB Q 1\r
Filter: ON LS Fc 100 Hz Gain 4 dB\r
Filter 4: ON HS 12dB Fc 8000 Hz Gain -3 dB\r
Filter 5: ON LSC 6 dB Fc 60 Hz Gain 2 dB\r
Filter 6: ON LP Fc 18000 Hz\r
Filter 7: ON HPQ Fc 20 Hz Q 0.5\r
Filter 8: ON NO Fc 50 Hz\r
Filter 9: ON BP Fc 1000 Hz BW Oct 1\r
Filter 10: ON AP Fc 1000 Hz Q 0.7\r
Filter 11: ON None\r
Filter 12: ON PK Fc 300 Hz Gain 2 dB\r
filter 13: on pk fc 2khz gain 1db q 2\r
Filter 14: ON HS Fc 4000 Hz Gain 3 dB Q 0.7\r
GraphicEQ: 10 -3; 20 -2\r
Channel: L\r
Filter 15: ON PK Fc 100 Hz Gain 1 dB Q 1\r
Preamp: -10 dB\r
Channel: L R\r
Filter 16: ON PK Fc 250 Hz Gain 40 dB Q 1\r
Filter 17: ON PK Fc 1\u{a0}250 Hz Gain -1 dB Q 4\r
This line has no colon\r
";

    fn close(a: f32, b: f64, tol: f64) -> bool {
        (f64::from(a) - b).abs() <= tol
    }

    #[test]
    fn parses_a_real_autoeq_profile() {
        let p = parse(HD650);
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
        assert_eq!(p.preamp_db, -6.1);
        assert_eq!(p.bands.len(), 10);
        assert_eq!(p.bands[0], Band::new(BandKind::LowShelf, 105.0, 6.4, 0.7));
        assert_eq!(p.bands[1], Band::new(BandKind::Peak, 8800.0, 5.1, 1.42));
        assert_eq!(
            p.bands[5],
            Band::new(BandKind::HighShelf, 10_000.0, -2.1, 0.7)
        );
        assert_eq!(p.bands[9], Band::new(BandKind::Peak, 5332.0, -1.1, 5.75));
        let s = p.to_settings();
        assert!(s.enabled);
        assert_eq!((s.preamp_db, s.bands.len()), (-6.1, 10));
        for (text, preamp, gain) in [(AIRPODS, -3.9, 3.2), (AFUL, -4.5, -2.5)] {
            let p = parse(text);
            assert!(p.warnings.is_empty(), "{:?}", p.warnings);
            assert_eq!(p.preamp_db, preamp);
            assert_eq!(
                p.bands,
                vec![Band::new(BandKind::LowShelf, 105.0, gain, 0.7)]
            );
        }
    }

    #[test]
    fn parses_every_syntax_variant() {
        let p = parse(VARIANTS);
        assert!(close(p.preamp_db, -4.5, 1e-6), "{}", p.preamp_db);
        let b = &p.bands;
        assert_eq!(b.len(), 12, "{b:#?}");
        // Decimal commas, and "1,500" as a thousands separator in Fc.
        assert_eq!(b[0], Band::new(BandKind::Peak, 1500.0, -2.5, 1.41));
        // LS without Q: slope 0.9 at Fc.
        assert_eq!((b[1].kind, b[1].freq_hz), (BandKind::LowShelf, 100.0));
        assert!(close(b[1].q, 0.66986, 1e-4), "{}", b[1].q);
        // HS 12dB: corner frequency 8 kHz, S = 1.
        assert_eq!(b[2].kind, BandKind::HighShelf);
        assert!(
            close(b[2].freq_hz, 8000.0 / 10f64.powf(3.0 / 80.0), 0.01),
            "{}",
            b[2].freq_hz
        );
        assert!(close(b[2].q, std::f64::consts::FRAC_1_SQRT_2, 1e-6));
        // LSC 6 dB: midpoint 60 Hz, S = 0.5.
        assert_eq!((b[3].kind, b[3].freq_hz), (BandKind::LowShelf, 60.0));
        assert!(close(b[3].q, 0.49917, 1e-4), "{}", b[3].q);
        // Pass filters: default and given Q, gain ignored.
        assert_eq!(b[4], Band::new(BandKind::LowPass, 18_000.0, 0.0, DEFAULT_Q));
        assert_eq!(b[5], Band::new(BandKind::HighPass, 20.0, 0.0, 0.5));
        // Notch: default Q 30, clamped to 20.
        assert_eq!(b[6], Band::new(BandKind::Notch, 50.0, 0.0, MAX_Q));
        // Band-pass with a bandwidth of one octave.
        assert_eq!(b[7].kind, BandKind::BandPass);
        assert!(close(b[7].q, std::f64::consts::SQRT_2, 1e-6));
        // Lowercase keywords and attached units, kHz.
        assert_eq!(b[8], Band::new(BandKind::Peak, 2000.0, 1.0, 2.0));
        // HS with a Q: corner 4 kHz moved to the midpoint, Q kept.
        assert_eq!(b[9].kind, BandKind::HighShelf);
        assert!(close(b[9].freq_hz, 3663.0, 1.0), "{}", b[9].freq_hz);
        assert!(close(b[9].q, 0.7, 1e-6));
        // Gain clamped to +24 dB.
        assert_eq!(b[10], Band::new(BandKind::Peak, 250.0, MAX_GAIN_DB, 1.0));
        // A non-breaking space as a thousands separator.
        assert_eq!(b[11], Band::new(BandKind::Peak, 1250.0, -1.0, 4.0));
        let kinds: Vec<(usize, WarningKind)> = p
            .warnings
            .iter()
            .map(|w| (w.line, w.kind.clone()))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (6, WarningKind::FilterOff),
                (12, WarningKind::Clamped),
                (14, WarningKind::UnsupportedFilter("AP".into())),
                (16, WarningKind::InvalidFilter),
                (19, WarningKind::UnsupportedCommand("GraphicEQ".into())),
                (21, WarningKind::ChannelSpecific),
                (22, WarningKind::ChannelSpecific),
                (24, WarningKind::Clamped),
                (26, WarningKind::Unrecognized),
            ]
        );
        assert_eq!(
            p.warnings[2].to_string(),
            "line 14: filter type AP is not supported, skipped"
        );
    }

    #[test]
    fn malformed_values_are_skipped() {
        let text = "Preamp: loud\nPreamp: -2 dB extra\nFilter 1: PK Fc 100 Hz Gain 1 dB Q 1\n\
                    Filter 2: ON PK Fc -5 Hz Gain 1 dB Q 1\nFilter 3: ON PK Fc 100 Hz Gain 1 dB Q 0\n\
                    Filter 4: ON PK Fc 100 Hz Gain 1 dB Q 1 T60 5 ms\nFilter 5: ON PK Fc 100 Hz Gain x dB Q 1\n\
                    Filter 6: ON PK Fc 100 Hz Gain 1 dBm Q 1\nFilter 7: ON\nFilter 8: ON LS Fc 100 Hz Q 1\n\
                    Filter 9: ON PK Fc inf Hz Gain 1 dB Q 1\nPreamp: 1e400 dB\n";
        let p = parse(text);
        assert!(p.bands.is_empty(), "{:?}", p.bands);
        assert_eq!(p.preamp_db, 0.0);
        let kinds: Vec<WarningKind> = p.warnings.iter().map(|w| w.kind.clone()).collect();
        let mut want = vec![WarningKind::InvalidPreamp; 2];
        want.extend(vec![WarningKind::InvalidFilter; 9]);
        want.push(WarningKind::InvalidPreamp);
        assert_eq!(kinds, want);
    }

    #[test]
    fn keeps_sixteen_filters_and_warns_once() {
        let mut text = String::from("Preamp: -40 dB\n");
        for i in 1..=20 {
            text.push_str(&format!(
                "Filter {i}: ON PK Fc {} Hz Gain -1 dB Q 1\n",
                100 * i
            ));
        }
        let p = parse(&text);
        assert_eq!(p.bands.len(), MAX_BANDS);
        assert_eq!(p.bands[15].freq_hz, 1600.0);
        assert_eq!(p.preamp_db, -MAX_PREAMP_DB);
        assert_eq!(
            p.warnings,
            vec![
                Warning {
                    line: 1,
                    kind: WarningKind::Clamped
                },
                Warning {
                    line: 18,
                    kind: WarningKind::TooManyFilters { dropped: 4 }
                },
            ]
        );
    }

    #[test]
    fn exports_the_same_format() {
        let p = parse(HD650);
        let text = p.to_text();
        let want = "Preamp: -6.1 dB
Filter 1: ON LSC Fc 105 Hz Gain 6.4 dB Q 0.7
Filter 2: ON PK Fc 8800 Hz Gain 5.1 dB Q 1.42
Filter 3: ON PK Fc 118 Hz Gain -3.1 dB Q 0.5
Filter 4: ON PK Fc 37 Hz Gain 0.7 dB Q 3.96
Filter 5: ON PK Fc 3169 Hz Gain -1.7 dB Q 3.89
Filter 6: ON HSC Fc 10000 Hz Gain -2.1 dB Q 0.7
Filter 7: ON PK Fc 1227 Hz Gain -1.2 dB Q 2.53
Filter 8: ON PK Fc 2055 Hz Gain 1.2 dB Q 3.23
Filter 9: ON PK Fc 587 Hz Gain 0.4 dB Q 1.19
Filter 10: ON PK Fc 5332 Hz Gain -1.1 dB Q 5.75
";
        assert_eq!(text, want);
        let pass = to_text(
            -0.0,
            &[
                Band::new(BandKind::LowPass, 31.125, 3.0, DEFAULT_Q),
                Band {
                    enabled: false,
                    ..Band::new(BandKind::Notch, 50.0, 0.0, 20.0)
                },
            ],
        );
        assert_eq!(
            pass,
            "Preamp: 0 dB\nFilter 1: ON LPQ Fc 31.1250 Hz Q 0.70710677\nFilter 2: OFF NO Fc 50 Hz Q 20\n"
        );
    }

    #[test]
    fn export_round_trips() {
        let bands = vec![
            Band::new(BandKind::Peak, 31.125, -0.0, 0.70710677),
            Band::new(BandKind::LowShelf, 105.0, 6.4, 0.7),
            Band::new(BandKind::HighShelf, 12_345.6, -11.75, 1.3),
            Band::new(BandKind::LowPass, 19_999.9, 0.0, 0.5),
            Band::new(BandKind::HighPass, 10.0, 0.0, 20.0),
            Band::new(BandKind::BandPass, 1000.5, 0.0, 0.1),
            Band::new(BandKind::Notch, 50.0, 0.0, 12.0),
            Band::new(BandKind::Peak, 1.0e-3, 99.0, 1.0),
        ];
        let text = to_text(-7.25, &bands);
        let back = parse(&text);
        assert!(back.warnings.is_empty(), "{:?}\n{text}", back.warnings);
        assert_eq!(back.preamp_db, -7.25);
        let want: Vec<Band> = bands.iter().map(Band::sanitized).collect();
        assert_eq!(back.bands, want);
        // And once more: the text is stable.
        assert_eq!(back.to_text(), text);
    }

    #[test]
    fn decodes_utf16_and_bom() {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in AIRPODS.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(parse_bytes(&bytes), parse(AIRPODS));
        let mut be = vec![0xFE, 0xFF];
        for unit in AIRPODS.encode_utf16() {
            be.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(parse_bytes(&be), parse(AIRPODS));
        let mut utf8 = vec![0xEF, 0xBB, 0xBF];
        utf8.extend_from_slice(HD650.as_bytes());
        assert_eq!(parse_bytes(&utf8), parse(HD650));
    }

    /// Lines in the format of AutoEQ's `results/INDEX.md`, quirks included.
    const INDEX: &str = "---
# Index
This is a list of all the headphones and the measurements they were made from.

- [64 Audio A12t](./crinacle/711%20in-ear/64%20Audio%20A12t) by crinacle on 711
- [64 Audio N8  (CIEM)](./crinacle/711%20in-ear/64%20Audio%20N8%20%20(CIEM)) by crinacle on 711
- [AFUL Performer 5+2](./HypetheSonics/GRAS%20RA0045%20in-ear/AFUL%20Performer%205+2) by HypetheSonics on GRAS RA0045
- [AKG K371](./oratory1990/over-ear/AKG%20K371) by oratory1990
- [AKG K371](./crinacle/GRAS%2043AG-7%20over-ear/AKG%20K371) by crinacle on GRAS 43AG-7
- [Allen & Heath XD-53](./Rtings/over-ear/Allen%20&%20Heath%20XD-53) by Rtings
- [Alpha Omega Omega on-off-off)](./Super%20Review/in-ear/Alpha%20Omega%20Omega%20on-off-off)) by Super Review
- [Apple AirPods (1st generation)](./Rtings/earbud/Apple%20AirPods%20(1st%20generation)) by Rtings
- [Apple AirPods Pro](./oratory1990/in-ear/Apple%20AirPods%20Pro) by oratory1990
- [Apple AirPods Pro 2](./oratory1990/in-ear/Apple%20AirPods%20Pro%202) by oratory1990
- [Koss KSC75](./Regan%20Cipher/HMS%20II.3%20earbud/Koss%20KSC75) by Regan Cipher on HMS II.3
- [Massdrop x Sennheiser HD 6XX](./crinacle/GRAS%2043AG-7%20over-ear/Massdrop%20x%20Sennheiser%20HD%206XX) by crinacle on GRAS 43AG-7
- [Sennheiser HD 600](./oratory1990/over-ear/Sennheiser%20HD%20600) by oratory1990
- [Sennheiser HD 650](./Rtings/over-ear/Sennheiser%20HD%20650) by Rtings
- [Sennheiser HD 650](./Innerfidelity/over-ear/Sennheiser%20HD%20650) by Innerfidelity
- [Sennheiser HD 650](./crinacle/GRAS%2043AG-7%20over-ear/Sennheiser%20HD%20650) by crinacle on GRAS 43AG-7
- [Sennheiser HD 650](./oratory1990/over-ear/Sennheiser%20HD%20650) by oratory1990
- [Sennheiser HD 660 S](./oratory1990/over-ear/Sennheiser%20HD%20660%20S) by oratory1990
- [Sennheiser HD 6XX](./oratory1990/over-ear/Sennheiser%20HD%206XX) by oratory1990
- [Sennheiser IE 600](./Ted's%20Squig%20Hoard/711%20in-ear/Sennheiser%20IE%20600) by Ted's Squig Hoard on 711
- [Sony IER-Z1R](./crinacle/Bruel%20&%20Kjaer%204620%20in-ear/Sony%20IER-Z1R) by crinacle on Bruel & Kjaer 4620
- [Sony WH-1000XM4](./oratory1990/over-ear/Sony%20WH-1000XM4) by oratory1990
- [écoute Audio TH1 (passive)](./Headphone.com%20Legacy/over-ear/%C3%A9coute%20Audio%20TH1%20(passive)) by Headphone.com Legacy
- [Sennheiser HD 800 S](./Kuulokenurkka/EARS%20+%20711%20over-ear/Sennheiser%20HD%20800%20S) by Kuulokenurkka on EARS + 711
- broken line
- [No link]
- [Too short](./oratory1990) by oratory1990
";

    fn entries() -> Vec<IndexEntry> {
        parse_index(INDEX)
    }

    fn find<'a>(entries: &'a [IndexEntry], name: &str, source: &str) -> &'a IndexEntry {
        entries
            .iter()
            .find(|e| e.name == name && e.source == source)
            .expect(name)
    }

    #[test]
    fn parses_the_index() {
        let e = entries();
        assert_eq!(e.len(), 24);
        let aful = find(&e, "AFUL Performer 5+2", "HypetheSonics");
        assert_eq!(
            (aful.form.as_str(), aful.rig.as_str(), aful.path.as_str()),
            (
                "in-ear",
                "GRAS RA0045",
                "HypetheSonics/GRAS RA0045 in-ear/AFUL Performer 5+2"
            )
        );
        let hd650 = find(&e, "Sennheiser HD 650", "oratory1990");
        assert_eq!((hd650.form.as_str(), hd650.rig.as_str()), ("over-ear", ""));
        assert_eq!(hd650.path, "oratory1990/over-ear/Sennheiser HD 650");
        let odd = find(&e, "Alpha Omega Omega on-off-off)", "Super Review");
        assert_eq!(
            odd.path,
            "Super Review/in-ear/Alpha Omega Omega on-off-off)"
        );
        let spaced = find(&e, "64 Audio N8  (CIEM)", "crinacle");
        assert_eq!(spaced.path, "crinacle/711 in-ear/64 Audio N8  (CIEM)");
        assert_eq!(spaced.rig, "711");
        let ecoute = find(&e, "écoute Audio TH1 (passive)", "Headphone.com Legacy");
        assert_eq!(
            ecoute.path,
            "Headphone.com Legacy/over-ear/écoute Audio TH1 (passive)"
        );
        let koss = find(&e, "Koss KSC75", "Regan Cipher");
        assert_eq!(
            (koss.form.as_str(), koss.rig.as_str()),
            ("earbud", "HMS II.3")
        );
        let hd800 = find(&e, "Sennheiser HD 800 S", "Kuulokenurkka");
        assert_eq!(
            (hd800.form.as_str(), hd800.rig.as_str()),
            ("over-ear", "EARS + 711")
        );
        let ier = find(&e, "Sony IER-Z1R", "crinacle");
        assert_eq!(ier.rig, "Bruel & Kjaer 4620");
        // Absolute links work too.
        let abs = parse_index(
            "* [X](https://github.com/jaakkopasanen/AutoEq/blob/master/results/Rtings/over-ear/X) by Rtings",
        );
        assert_eq!(abs.len(), 1);
        assert_eq!(abs[0].path, "Rtings/over-ear/X");
    }

    #[test]
    fn builds_raw_profile_urls() {
        let e = entries();
        let url = |name: &str, source: &str| profile_url(find(&e, name, source));
        assert_eq!(
            url("Sennheiser HD 650", "oratory1990"),
            "https://raw.githubusercontent.com/jaakkopasanen/AutoEq/master/results/oratory1990/over-ear/Sennheiser%20HD%20650/Sennheiser%20HD%20650%20ParametricEQ.txt"
        );
        assert_eq!(
            url("Apple AirPods (1st generation)", "Rtings"),
            format!("{RESULTS_BASE}Rtings/earbud/Apple%20AirPods%20%281st%20generation%29/Apple%20AirPods%20%281st%20generation%29%20ParametricEQ.txt")
        );
        assert_eq!(
            url("AFUL Performer 5+2", "HypetheSonics"),
            format!("{RESULTS_BASE}HypetheSonics/GRAS%20RA0045%20in-ear/AFUL%20Performer%205%2B2/AFUL%20Performer%205%2B2%20ParametricEQ.txt")
        );
        assert!(url("Allen & Heath XD-53", "Rtings").contains("/Allen%20%26%20Heath%20XD-53/"));
        assert!(
            url("écoute Audio TH1 (passive)", "Headphone.com Legacy").starts_with(&format!(
                "{RESULTS_BASE}Headphone.com%20Legacy/over-ear/%C3%A9coute%20Audio"
            ))
        );
        assert!(url("Sennheiser IE 600", "Ted's Squig Hoard").contains("/Ted%27s%20Squig%20Hoard/"));
    }

    #[test]
    fn fetches_the_index_through_http() {
        let mock = MockHttp::new();
        mock.on(INDEX_URL, 200, INDEX);
        let list = fetch_index(&mock).expect("index");
        assert_eq!(list, entries());
        let reqs = mock.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].url, INDEX_URL);
        assert_eq!(reqs[0].timeout_ms, INDEX_TIMEOUT_MS);
        assert_eq!(
            reqs[0].header_value("User-Agent"),
            Some(build_info::user_agent().as_str())
        );
        assert_eq!(fetch_index_text(&mock).expect("text"), INDEX);
        // Not an index.
        let html = MockHttp::new();
        html.on(INDEX_URL, 200, "<html><body>Rate limited</body></html>");
        assert!(matches!(fetch_index(&html), Err(AutoEqError::Invalid(_))));
        // Too large.
        let big = MockHttp::new();
        big.on(INDEX_URL, 200, &"x".repeat(MAX_INDEX_BYTES + 1));
        assert_eq!(
            fetch_index(&big),
            Err(AutoEqError::TooLarge {
                limit: MAX_INDEX_BYTES
            })
        );
        // Transport failure and server error.
        let down = MockHttp::new();
        down.on_error(INDEX_URL, NetError::Timeout);
        assert_eq!(fetch_index(&down), Err(AutoEqError::Net(NetError::Timeout)));
        let err = MockHttp::new();
        err.on(INDEX_URL, 503, "");
        assert_eq!(fetch_index(&err), Err(AutoEqError::Status(503)));
    }

    #[test]
    fn fetches_profiles_through_http() {
        let e = entries();
        let hd650 = find(&e, "Sennheiser HD 650", "oratory1990");
        let mock = MockHttp::new();
        mock.on(&profile_url(hd650), 200, HD650);
        let p = fetch_profile(&mock, hd650).expect("profile");
        assert_eq!(p, parse(HD650));
        let req = &mock.requests()[0];
        assert_eq!(req.url, profile_url(hd650));
        assert_eq!(req.timeout_ms, PROFILE_TIMEOUT_MS);
        let k371 = find(&e, "AKG K371", "oratory1990");
        // An unregistered URL fails like a network error; 404 is "not found".
        assert!(matches!(
            fetch_profile(&mock, k371),
            Err(AutoEqError::Net(NetError::Connect(_)))
        ));
        mock.on(&profile_url(k371), 404, "404: Not Found");
        assert_eq!(fetch_profile(&mock, k371), Err(AutoEqError::NotFound));
        let html = MockHttp::new();
        html.on(
            RESULTS_BASE,
            200,
            "<!DOCTYPE html><html><body>Oops</body></html>",
        );
        assert_eq!(
            fetch_profile(&html, hd650),
            Err(AutoEqError::Invalid("no filters in the profile".into()))
        );
        let big = MockHttp::new();
        big.on(
            RESULTS_BASE,
            200,
            &format!("{HD650}{}", "#".repeat(MAX_PROFILE_BYTES)),
        );
        assert_eq!(
            fetch_profile(&big, hd650),
            Err(AutoEqError::TooLarge {
                limit: MAX_PROFILE_BYTES
            })
        );
        let e = AutoEqError::Net(NetError::Timeout);
        assert!(std::error::Error::source(&e).is_some());
        assert_eq!(
            AutoEqError::Status(500).to_string(),
            "AutoEQ download returned HTTP 500"
        );
    }

    fn names(entries: &[IndexEntry], hits: &[usize]) -> Vec<String> {
        hits.iter()
            .map(|&i| format!("{} / {}", entries[i].name, entries[i].source))
            .collect()
    }

    #[test]
    fn search_ranks_the_best_matches_first() {
        let e = entries();
        let hd650 = vec![
            "Sennheiser HD 650 / oratory1990",
            "Sennheiser HD 650 / crinacle",
            "Sennheiser HD 650 / Rtings",
            "Sennheiser HD 650 / Innerfidelity",
        ];
        assert_eq!(names(&e, &search(&e, "hd650", 10)), hd650);
        assert_eq!(names(&e, &search(&e, "sennheiser 650", 10)), hd650);
        assert_eq!(names(&e, &search(&e, "  Sennheiser   HD-650 ", 10)), hd650);
        assert_eq!(names(&e, &search(&e, "hd650", 2)), hd650[..2].to_vec());
        assert_eq!(
            names(&e, &search(&e, "hd 6xx", 10)),
            vec![
                "Sennheiser HD 6XX / oratory1990",
                "Massdrop x Sennheiser HD 6XX / crinacle"
            ]
        );
        let pro = names(&e, &search(&e, "airpods pro", 10));
        assert_eq!(
            pro,
            vec![
                "Apple AirPods Pro / oratory1990",
                "Apple AirPods Pro 2 / oratory1990"
            ]
        );
        // Prefixes while typing: "hd 6" finds the whole family.
        let family = names(&e, &search(&e, "hd 6", 20));
        assert_eq!(family.len(), 8, "{family:?}");
        // Diacritics and case do not matter; letters and digits split.
        assert_eq!(
            names(&e, &search(&e, "ECOUTE th1", 10)),
            vec!["écoute Audio TH1 (passive) / Headphone.com Legacy"]
        );
        assert_eq!(
            names(&e, &search(&e, "wh1000xm4", 10)),
            vec!["Sony WH-1000XM4 / oratory1990"]
        );
        // A word may match the source or rig instead of the name.
        assert_eq!(
            names(&e, &search(&e, "crinacle hd650", 10)),
            vec!["Sennheiser HD 650 / crinacle"]
        );
        assert_eq!(search(&e, "k371 gras", 10).len(), 1);
        // Substrings from three characters.
        assert!(!search(&e, "heiser", 10).is_empty());
        assert!(search(&e, "ei", 10).is_empty());
        // Nothing for empty or unmatched queries.
        assert!(search(&e, "", 10).is_empty());
        assert!(search(&e, " - ", 10).is_empty());
        assert!(search(&e, "hd650", 0).is_empty());
        assert!(search(&e, "zzz top", 10).is_empty());
    }

    #[test]
    fn search_words() {
        assert_eq!(words("Sennheiser HD 650"), vec!["sennheiser", "hd", "650"]);
        assert_eq!(words("WH-1000XM4"), vec!["wh", "1000", "xm", "4"]);
        assert_eq!(words("Ïşık Ğüç ÆON"), vec!["isik", "guc", "aeon"]);
        assert_eq!(words("日本 x"), vec!["日本", "x"]);
        assert!(words("—").is_empty());
    }
}

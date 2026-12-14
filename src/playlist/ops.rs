//! Pure playlist operations (README §15, §6.1 Edit): column sorting with
//! natural ordering, the Edit › Sort presets, moving the selection, crop,
//! remove dead items and remove duplicates.
//!
//! Everything works on track id lists and returns new orders or index lists;
//! applying them to a [`Playlist`](super::model::Playlist) and recording them
//! in its [`History`](super::undo::History) is up to the caller.

use crate::library::track::TrackInfo;
use crate::util::text::fold;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Comparable value of one sort key of a track (see [`sort_value`]).
///
/// The order is: numbers numerically, text case-insensitively with natural
/// number ordering ("Track 2" < "Track 10"), and [`SortValue::Empty`] after
/// everything, so missing values sort last in ascending order (first in
/// descending order, which reverses the comparison). Values that compare
/// equal ("01" and "1", "a" and "A") are `==`.
#[derive(Clone, Debug)]
pub enum SortValue {
    Number(u64),
    /// Text already folded for comparison; build it with [`SortValue::text`].
    Text(String),
    /// Missing value (empty tag, unknown number, unknown track).
    Empty,
}

impl SortValue {
    /// Text value: surrounding whitespace is ignored, case is folded
    /// (Turkish-aware, see [`fold`]); empty text is [`SortValue::Empty`].
    pub fn text(s: &str) -> SortValue {
        let s = s.trim();
        if s.is_empty() {
            SortValue::Empty
        } else {
            SortValue::Text(fold(s))
        }
    }

    /// Path value: like [`SortValue::text`], but `\` and `/` sort before every
    /// other character, so paths order folder by folder (`A\x` < `A B\x`).
    pub fn path(s: &str) -> SortValue {
        match SortValue::text(s) {
            SortValue::Text(t) => SortValue::Text(t.replace(['\\', '/'], "\u{1}")),
            other => other,
        }
    }

    /// Number value where 0 means "unknown" ([`SortValue::Empty`]).
    pub fn nonzero(n: u64) -> SortValue {
        if n == 0 {
            SortValue::Empty
        } else {
            SortValue::Number(n)
        }
    }
}

impl Ord for SortValue {
    fn cmp(&self, other: &SortValue) -> Ordering {
        match (self, other) {
            (SortValue::Number(a), SortValue::Number(b)) => a.cmp(b),
            (SortValue::Text(a), SortValue::Text(b)) => natural_cmp_folded(a, b),
            (SortValue::Empty, SortValue::Empty) => Ordering::Equal,
            (SortValue::Empty, _) => Ordering::Greater,
            (_, SortValue::Empty) => Ordering::Less,
            (SortValue::Number(_), SortValue::Text(_)) => Ordering::Less,
            (SortValue::Text(_), SortValue::Number(_)) => Ordering::Greater,
        }
    }
}

impl PartialOrd for SortValue {
    fn partial_cmp(&self, other: &SortValue) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for SortValue {
    fn eq(&self, other: &SortValue) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for SortValue {}

/// Natural comparison of folded text: runs of ASCII digits compare by numeric
/// value (leading zeros ignored), everything else by code point. Works on the
/// UTF-8 bytes, whose order equals code point order; ASCII digit bytes never
/// occur inside multi-byte characters.
fn natural_cmp_folded(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    loop {
        let (x, y) = match (a.get(i), b.get(j)) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(&x), Some(&y)) => (x, y),
        };
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let (si, sj) = (i, j);
            while a.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
            while b.get(j).is_some_and(u8::is_ascii_digit) {
                j += 1;
            }
            let da = trim_zeros(a.get(si..i).unwrap_or_default());
            let db = trim_zeros(b.get(sj..j).unwrap_or_default());
            let ord = da.len().cmp(&db.len()).then_with(|| da.cmp(db));
            if ord != Ordering::Equal {
                return ord;
            }
        } else if x != y {
            return x.cmp(&y);
        } else {
            i += 1;
            j += 1;
        }
    }
}

fn trim_zeros(digits: &[u8]) -> &[u8] {
    let zeros = digits.iter().take_while(|&&d| d == b'0').count();
    digits.get(zeros..).unwrap_or_default()
}

/// The sort value of `t` for a column key (`ui::widgets::listview::Col::key`):
///
/// - text, compared naturally: `title` (as displayed: the file name when
///   untagged), `artist`, `album`, `album_artist` (falls back to `artist`),
///   `date`, `genre`, `codec`, `filename` and `path` (both from `t.path`;
///   `path` orders folder by folder);
/// - numbers, 0 = empty: `duration`, `disc`, `bitrate`, `samplerate`,
///   `rating`, `last_played`; `playcount` (0 is a count, not empty);
/// - `bpm` (tenths) and `key` (around the Camelot wheel, other text after);
/// - `true_peak`, `lra` and their album values (hundredths);
/// - `tracknumber`: disc, then track (a missing disc counts as disc 1;
///   empty without a track number);
/// - `mark` is always empty; other keys use [`TrackInfo::field`] as text.
pub fn sort_value(t: &TrackInfo, key: &str) -> SortValue {
    match key {
        "tracknumber" => {
            if t.track_no == 0 {
                SortValue::Empty
            } else {
                SortValue::Number((u64::from(t.disc_no.max(1)) << 32) | u64::from(t.track_no))
            }
        }
        "title" => SortValue::text(&t.display_title()),
        "artist" => SortValue::text(&t.artist),
        "album" => SortValue::text(&t.album),
        "album_artist" => SortValue::text(t.album_artist_or_artist()),
        "date" => SortValue::text(&t.date),
        "genre" => SortValue::text(&t.genre),
        "codec" => SortValue::text(&t.codec),
        "filename" => SortValue::text(t.file_name()),
        "path" => SortValue::path(&t.path),
        "duration" => SortValue::nonzero(t.duration_ms),
        "disc" => SortValue::nonzero(u64::from(t.disc_no)),
        "bitrate" => SortValue::nonzero(u64::from(t.bitrate)),
        "samplerate" => SortValue::nonzero(u64::from(t.samplerate)),
        "rating" => SortValue::nonzero(u64::from(t.rating)),
        "last_played" => SortValue::nonzero(u64::try_from(t.last_played).unwrap_or(0)),
        "playcount" => SortValue::Number(u64::from(t.play_count)),
        // Faz 44: tempo in tenths; keys around the Camelot wheel (other text after).
        "bpm" => t.bpm.map_or(SortValue::Empty, |b| {
            SortValue::nonzero((f64::from(b) * 10.0).round() as u64)
        }),
        // Faz 46: dB and LU in hundredths (true peaks from −200 dBTP up).
        "true_peak" | "album_true_peak" | "lra" | "album_lra" => {
            let v = match key {
                "true_peak" => t.true_peak,
                "album_true_peak" => t.album_true_peak,
                "lra" => t.lra,
                _ => t.album_lra,
            };
            v.map_or(SortValue::Empty, |v| {
                SortValue::Number(((f64::from(v) + 200.0).max(0.0) * 100.0).round() as u64)
            })
        }
        "key" => match crate::library::musickey::Key::parse(&t.key) {
            Some(k) => SortValue::Number(u64::from(k.order())),
            None if t.key.is_empty() => SortValue::Empty,
            None => SortValue::text(&t.key),
        },
        "mark" => SortValue::Empty,
        other => t
            .field(other)
            .map_or(SortValue::Empty, |s| SortValue::text(&s)),
    }
}

/// Stable sort of `items` by one column key (see [`sort_value`]); unknown
/// tracks have empty values. `descending` reverses the comparison; items with
/// equal values keep their order either way.
pub fn sort(
    items: &[u32],
    key: &str,
    descending: bool,
    info: impl Fn(u32) -> Option<Arc<TrackInfo>>,
) -> Vec<u32> {
    sort_by_cached(items, descending, |id| {
        info(id).map_or(SortValue::Empty, |t| sort_value(&t, key))
    })
}

/// Edit › Sort entries (README §6.1).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum SortPreset {
    /// Artist, then album, disc, track.
    Artist,
    /// Album, then disc, track.
    Album,
    Title,
    /// Disc, then track.
    TrackNumber,
    FilePath,
    /// Shuffle, deterministic for a seed.
    Randomize,
    Reverse,
}

impl SortPreset {
    pub const ALL: [SortPreset; 7] = [
        SortPreset::Artist,
        SortPreset::Album,
        SortPreset::Title,
        SortPreset::TrackNumber,
        SortPreset::FilePath,
        SortPreset::Randomize,
        SortPreset::Reverse,
    ];

    /// The [`sort_value`] keys compared in order; empty for Randomize and
    /// Reverse.
    pub fn keys(self) -> &'static [&'static str] {
        match self {
            SortPreset::Artist => &["artist", "album", "tracknumber"],
            SortPreset::Album => &["album", "tracknumber"],
            SortPreset::Title => &["title"],
            SortPreset::TrackNumber => &["tracknumber"],
            SortPreset::FilePath => &["path"],
            SortPreset::Randomize | SortPreset::Reverse => &[],
        }
    }
}

/// Applies an Edit › Sort preset (ascending, stable). `rng_seed` is used by
/// [`SortPreset::Randomize`] only: the same seed gives the same order.
pub fn sort_preset(
    items: &[u32],
    preset: SortPreset,
    info: impl Fn(u32) -> Option<Arc<TrackInfo>>,
    rng_seed: u64,
) -> Vec<u32> {
    match preset {
        SortPreset::Randomize => shuffle(items, rng_seed),
        SortPreset::Reverse => items.iter().rev().copied().collect(),
        _ => {
            let keys = preset.keys();
            sort_by_cached(items, false, |id| match info(id) {
                Some(t) => keys.iter().map(|k| sort_value(&t, k)).collect(),
                None => vec![SortValue::Empty; keys.len()],
            })
        }
    }
}

/// Stable sort by a key computed once per item.
pub fn sort_by_cached<K: Ord>(items: &[u32], descending: bool, key: impl Fn(u32) -> K) -> Vec<u32> {
    let mut keyed: Vec<(K, u32)> = items.iter().map(|&id| (key(id), id)).collect();
    if descending {
        keyed.sort_by(|a, b| b.0.cmp(&a.0));
    } else {
        keyed.sort_by(|a, b| a.0.cmp(&b.0));
    }
    keyed.into_iter().map(|(_, id)| id).collect()
}

/// Fisher–Yates shuffle driven by [`XorShift`].
fn shuffle(items: &[u32], seed: u64) -> Vec<u32> {
    let mut out = items.to_vec();
    let mut rng = XorShift::new(seed);
    for i in (1..out.len()).rev() {
        let j = rng.below(i as u64 + 1) as usize;
        out.swap(i, j);
    }
    out
}

/// xorshift64 generator; the seed is scrambled with SplitMix64 so nearby
/// seeds give unrelated sequences.
pub(crate) struct XorShift(u64);

impl XorShift {
    pub(crate) fn new(seed: u64) -> XorShift {
        let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        // xorshift never leaves the all-zero state.
        XorShift(if z == 0 { 0x9E37_79B9_7F4A_7C15 } else { z })
    }

    pub(crate) fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// A value in `0..n` (`n > 0`) by multiply-shift.
    pub(crate) fn below(&mut self, n: u64) -> u64 {
        ((u128::from(self.next_u64()) * u128::from(n)) >> 64) as u64
    }
}

/// Moves the selected rows, keeping their relative order, to the insertion
/// gap `to` (`0..=len`, "before original row `to`"; larger values mean the
/// end). Returns the new order and the new indices of the moved rows.
/// `selected` may be in any order; repeated and out-of-range indices are
/// ignored. Dropping a contiguous selection inside or next to itself keeps
/// the order; a scattered selection is gathered at the gap.
pub fn move_selection(items: &[u32], selected: &[usize], to: usize) -> (Vec<u32>, Vec<usize>) {
    let mut mask = vec![false; items.len()];
    for &i in selected {
        if let Some(m) = mask.get_mut(i) {
            *m = true;
        }
    }
    let moved: Vec<u32> = items
        .iter()
        .zip(&mask)
        .filter_map(|(&id, &m)| m.then_some(id))
        .collect();
    if moved.is_empty() {
        return (items.to_vec(), Vec::new());
    }
    let to = to.min(items.len());
    // Unselected rows before the gap: where the moved block starts.
    let start = mask
        .get(..to)
        .unwrap_or_default()
        .iter()
        .filter(|&&m| !m)
        .count();
    let mut rest = items
        .iter()
        .zip(&mask)
        .filter_map(|(&id, &m)| (!m).then_some(id));
    let mut out = Vec::with_capacity(items.len());
    out.extend(rest.by_ref().take(start));
    out.extend_from_slice(&moved);
    out.extend(rest);
    (out, (start..start + moved.len()).collect())
}

/// Indices of the items that repeat an earlier item (README §15 "Remove
/// duplicates": same `path#subsong`). `key_of` gives the key, normally
/// [`TrackInfo::key`]; keys compare case-insensitively by Windows rules (`/`
/// equals `\`, per-character simple uppercase, so "ß" is not "SS"). Items
/// without a key are duplicates only of the same id.
pub fn duplicates(items: &[u32], key_of: impl Fn(u32) -> Option<String>) -> Vec<usize> {
    let mut keys: HashSet<String> = HashSet::new();
    let mut ids: HashSet<u32> = HashSet::new();
    items
        .iter()
        .enumerate()
        .filter_map(|(i, &id)| {
            let fresh = match key_of(id) {
                Some(k) => keys.insert(windows_fold(&k)),
                None => ids.insert(id),
            };
            (!fresh).then_some(i)
        })
        .collect()
}

/// Case folding as Windows compares file names: each character maps to its
/// simple uppercase form (unchanged when that would be several characters);
/// `/` becomes `\`.
fn windows_fold(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c == '/' {
                return '\\';
            }
            let mut up = c.to_uppercase();
            match (up.next(), up.next()) {
                (Some(u), None) => u,
                _ => c,
            }
        })
        .collect()
}

/// Indices to remove for Edit › Crop: every index in `0..len` that is not
/// selected, ascending (all of them when nothing is selected).
pub fn crop(len: usize, selected: &[usize]) -> Vec<usize> {
    let mut keep = vec![false; len];
    for &i in selected {
        if let Some(k) = keep.get_mut(i) {
            *k = true;
        }
    }
    keep.iter()
        .enumerate()
        .filter_map(|(i, &k)| (!k).then_some(i))
        .collect()
}

/// Indices of the items whose file is missing (README §15 "Remove dead
/// items"). `exists` is asked once per distinct id; it should report streams
/// as existing. Run the file checks off the UI thread.
pub fn dead(items: &[u32], exists: impl Fn(u32) -> bool) -> Vec<usize> {
    let mut known: HashMap<u32, bool> = HashMap::new();
    items
        .iter()
        .enumerate()
        .filter_map(|(i, &id)| {
            let alive = *known.entry(id).or_insert_with(|| exists(id));
            (!alive).then_some(i)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn track(id: u32) -> TrackInfo {
        TrackInfo {
            id,
            path: format!("C:\\Music\\{id:02}.flac"),
            ..Default::default()
        }
    }

    /// The tracks' ids in order, and the map a lookup closure reads.
    fn library(tracks: Vec<TrackInfo>) -> (Vec<u32>, HashMap<u32, Arc<TrackInfo>>) {
        let ids = tracks.iter().map(|t| t.id).collect();
        let map = tracks.into_iter().map(|t| (t.id, Arc::new(t))).collect();
        (ids, map)
    }

    fn with_artists(artists: &[&str]) -> (Vec<u32>, HashMap<u32, Arc<TrackInfo>>) {
        library(
            artists
                .iter()
                .enumerate()
                .map(|(i, a)| TrackInfo {
                    artist: a.to_string(),
                    ..track(i as u32 + 1)
                })
                .collect(),
        )
    }

    fn sorted(
        lib: &(Vec<u32>, HashMap<u32, Arc<TrackInfo>>),
        key: &str,
        descending: bool,
    ) -> Vec<u32> {
        sort(&lib.0, key, descending, |id| lib.1.get(&id).cloned())
    }

    #[test]
    fn natural_text_order_ignores_case() {
        let lib = with_artists(&[
            "Track 10",
            "track 2",
            "TRACK 1",
            "beta",
            "Alpha",
            "Track 02b",
        ]);
        assert_eq!(sorted(&lib, "artist", false), [5, 4, 3, 2, 6, 1]);
        assert_eq!(sorted(&lib, "artist", true), [1, 6, 2, 3, 4, 5]);
        // Turkish dotted / dotless i fold together.
        let lib = with_artists(&["Ib", "ıa", "İc", "id"]);
        assert_eq!(sorted(&lib, "artist", false), [2, 1, 3, 4]);
    }

    #[test]
    fn sorting_is_stable_both_ways() {
        let lib = with_artists(&["b", "A", "a", "B", "a", "01", "1"]);
        assert_eq!(sorted(&lib, "artist", false), [6, 7, 2, 3, 5, 1, 4]);
        assert_eq!(sorted(&lib, "artist", true), [1, 4, 2, 3, 5, 6, 7]);
    }

    #[test]
    fn empty_values_last_ascending() {
        let lib = with_artists(&["b", "", "a", "  ", "c"]);
        assert_eq!(sorted(&lib, "artist", false), [3, 1, 5, 2, 4]);
        assert_eq!(sorted(&lib, "artist", true), [2, 4, 5, 1, 3]);
        // Unknown tracks have empty values too.
        let items = [7, 3, 1];
        let got = sort(&items, "artist", false, |id| lib.1.get(&id).cloned());
        assert_eq!(got, [3, 1, 7]);
    }

    #[test]
    fn numbers_sort_numerically() {
        let lib = library(
            [320, 128, 0, 1411, 96]
                .iter()
                .enumerate()
                .map(|(i, &b)| TrackInfo {
                    bitrate: b,
                    play_count: [5, 0, 2, 0, 10][i],
                    ..track(i as u32 + 1)
                })
                .collect(),
        );
        assert_eq!(sorted(&lib, "bitrate", false), [5, 2, 1, 4, 3]);
        assert_eq!(sorted(&lib, "bitrate", true), [3, 4, 1, 2, 5]);
        // A play count of 0 is a value, not empty.
        assert_eq!(sorted(&lib, "playcount", false), [2, 4, 3, 1, 5]);
    }

    #[test]
    fn tracknumber_sorts_by_disc_then_track() {
        let lib = library(
            [(2, 1), (1, 10), (1, 2), (0, 3), (0, 0), (3, 0)]
                .iter()
                .enumerate()
                .map(|(i, &(disc_no, track_no))| TrackInfo {
                    disc_no,
                    track_no,
                    ..track(i as u32 + 1)
                })
                .collect(),
        );
        assert_eq!(sorted(&lib, "tracknumber", false), [3, 4, 2, 1, 5, 6]);
        assert_eq!(sorted(&lib, "disc", false), [2, 3, 1, 6, 4, 5]);
    }

    #[test]
    fn sort_values_of_each_key() {
        let t = TrackInfo {
            path: "C:\\Music\\Mara Velden\\Cold Fruit\\07 Paper Boats.FLAC".into(),
            artist: "Mara Velden".into(),
            date: "2019".into(),
            genre: "Folk".into(),
            codec: "FLAC".into(),
            comment: "Live".into(),
            duration_ms: 241_000,
            samplerate: 44_100,
            rating: 4,
            last_played: 1_700_000_000,
            ..Default::default()
        };
        let text = |s: &str| SortValue::Text(s.to_string());
        assert_eq!(sort_value(&t, "title"), text("07 paper boats"));
        assert_eq!(sort_value(&t, "album_artist"), text("mara velden"));
        assert_eq!(sort_value(&t, "album"), SortValue::Empty);
        assert_eq!(sort_value(&t, "date"), text("2019"));
        assert_eq!(sort_value(&t, "genre"), text("folk"));
        assert_eq!(sort_value(&t, "codec"), text("flac"));
        assert_eq!(sort_value(&t, "filename"), text("07 paper boats.flac"));
        assert_eq!(
            sort_value(&t, "path"),
            text("c:\u{1}music\u{1}mara velden\u{1}cold fruit\u{1}07 paper boats.flac")
        );
        assert_eq!(sort_value(&t, "duration"), SortValue::Number(241_000));
        assert_eq!(sort_value(&t, "samplerate"), SortValue::Number(44_100));
        assert_eq!(sort_value(&t, "rating"), SortValue::Number(4));
        assert_eq!(
            sort_value(&t, "last_played"),
            SortValue::Number(1_700_000_000)
        );
        assert_eq!(sort_value(&t, "playcount"), SortValue::Number(0));
        for key in ["bitrate", "disc", "tracknumber", "mark", "nonsense"] {
            assert_eq!(sort_value(&t, key), SortValue::Empty, "{key}");
        }
        assert_eq!(sort_value(&t, "comment"), text("live"));
        let untagged = TrackInfo {
            last_played: -5,
            ..TrackInfo::default()
        };
        assert_eq!(sort_value(&untagged, "last_played"), SortValue::Empty);
        assert_eq!(sort_value(&untagged, "path"), SortValue::Empty);
    }

    /// Faz 44 / 46: tempo, key and the scan's loudness values sort as numbers, the
    /// tracks without one last.
    #[test]
    fn measured_values_sort_as_numbers() {
        let t = |bpm: Option<f32>, key: &str, tp: Option<f32>, lra: Option<f32>| TrackInfo {
            bpm,
            key: key.into(),
            true_peak: tp,
            lra,
            album_true_peak: tp,
            album_lra: lra,
            ..Default::default()
        };
        let a = t(Some(92.4), "Am", Some(-3.5), Some(4.2));
        let b = t(Some(128.0), "C", Some(0.48), Some(11.0));
        let none = t(None, "", None, None);
        for key in ["bpm", "true_peak", "lra", "album_true_peak", "album_lra"] {
            assert!(sort_value(&a, key) < sort_value(&b, key), "{key}");
            assert_eq!(sort_value(&none, key), SortValue::Empty, "{key}");
        }
        assert_eq!(sort_value(&a, "bpm"), SortValue::Number(924));
        assert_eq!(sort_value(&b, "true_peak"), SortValue::Number(20_048));
        // Am and C share the Camelot number (8A, 8B).
        assert!(sort_value(&a, "key") < sort_value(&b, "key"));
        assert_eq!(sort_value(&none, "key"), SortValue::Empty);
    }

    #[test]
    fn sort_value_ordering() {
        let t = SortValue::text;
        assert!(t("Track 2") < t("track 10"));
        assert!(t("a2b") < t("a10a"));
        assert!(t("x") < t("x1"));
        assert!(t("1") < t("a"));
        assert_eq!(t("Track 01"), t("track 1"));
        assert_eq!(t("  A "), t("a"));
        assert!(t("zzz") < SortValue::Empty);
        assert!(SortValue::Number(u64::MAX) < SortValue::Empty);
        assert!(SortValue::Number(5) < t("0"));
        assert_eq!(SortValue::Empty, t(" "));
        assert!(t("99999999999999999999999") > t("99999999999999999999998"));
        assert!(t("é") > t("z"));
    }

    #[test]
    fn album_artist_falls_back_to_artist() {
        let lib = library(vec![
            TrackInfo {
                artist: "Zed".into(),
                album_artist: "Ann".into(),
                ..track(1)
            },
            TrackInfo {
                artist: "Bob".into(),
                ..track(2)
            },
            TrackInfo {
                album_artist: "Cat".into(),
                ..track(3)
            },
            track(4),
        ]);
        assert_eq!(sorted(&lib, "album_artist", false), [1, 2, 3, 4]);
    }

    #[test]
    fn paths_order_folder_by_folder() {
        let paths = [
            "C:\\Music\\A B\\x.flac",
            "C:\\Music\\A\\z.flac",
            "c:/music/a/Y.flac",
            "D:\\b.flac",
            "C:\\Music\\A\\Disc 10\\1.flac",
            "C:\\Music\\A\\Disc 9\\1.flac",
        ];
        let lib = library(
            paths
                .iter()
                .enumerate()
                .map(|(i, p)| TrackInfo {
                    path: p.to_string(),
                    ..track(i as u32 + 1)
                })
                .collect(),
        );
        assert_eq!(sorted(&lib, "path", false), [6, 5, 3, 2, 1, 4]);
        assert_eq!(sorted(&lib, "filename", false), [5, 6, 4, 1, 3, 2]);
    }

    fn album_track(
        id: u32,
        artist: &str,
        album: &str,
        disc: u32,
        no: u32,
        title: &str,
    ) -> TrackInfo {
        TrackInfo {
            artist: artist.into(),
            album: album.into(),
            disc_no: disc,
            track_no: no,
            title: title.into(),
            path: format!("C:\\Music\\{artist}\\{album}\\{disc}-{no:02} {title}.flac"),
            ..track(id)
        }
    }

    fn preset_library() -> (Vec<u32>, HashMap<u32, Arc<TrackInfo>>) {
        library(vec![
            album_track(1, "Northern Static", "Low Tide Radio", 1, 2, "Static Bloom"),
            album_track(2, "Mara Velden", "Cold Fruit", 2, 1, "Paper Boats"),
            album_track(
                3,
                "Northern Static",
                "Low Tide Radio",
                1,
                1,
                "Harbour Lights",
            ),
            album_track(4, "Mara Velden", "Cold Fruit", 1, 10, "Orchard"),
            album_track(5, "Mara Velden", "Amber", 1, 3, "Glass"),
            album_track(6, "mara velden", "Cold Fruit", 1, 2, "Kites"),
            album_track(7, "Aaron", "Zebra", 1, 1, "Zoo"),
        ])
    }

    fn preset(
        lib: &(Vec<u32>, HashMap<u32, Arc<TrackInfo>>),
        p: SortPreset,
        seed: u64,
    ) -> Vec<u32> {
        sort_preset(&lib.0, p, |id| lib.1.get(&id).cloned(), seed)
    }

    #[test]
    fn sort_presets() {
        let lib = preset_library();
        assert_eq!(preset(&lib, SortPreset::Artist, 0), [7, 5, 6, 4, 2, 3, 1]);
        assert_eq!(preset(&lib, SortPreset::Album, 0), [5, 6, 4, 2, 3, 1, 7]);
        assert_eq!(preset(&lib, SortPreset::Title, 0), [5, 3, 6, 4, 2, 1, 7]);
        assert_eq!(
            preset(&lib, SortPreset::TrackNumber, 0),
            [3, 7, 1, 6, 5, 4, 2]
        );
        assert_eq!(preset(&lib, SortPreset::FilePath, 0), [7, 5, 6, 4, 2, 3, 1]);
        assert_eq!(preset(&lib, SortPreset::Reverse, 0), [7, 6, 5, 4, 3, 2, 1]);
        // Unknown tracks go last.
        let items = [9, 1, 3];
        let got = sort_preset(&items, SortPreset::Artist, |id| lib.1.get(&id).cloned(), 0);
        assert_eq!(got, [3, 1, 9]);
        assert_eq!(SortPreset::ALL.len(), 7);
        assert!(SortPreset::Randomize.keys().is_empty());
    }

    #[test]
    fn randomize_is_a_deterministic_permutation() {
        let items: Vec<u32> = (1..=50).collect();
        let none = |_: u32| None;
        let a = sort_preset(&items, SortPreset::Randomize, none, 7);
        let b = sort_preset(&items, SortPreset::Randomize, none, 7);
        let c = sort_preset(&items, SortPreset::Randomize, none, 8);
        let zero = sort_preset(&items, SortPreset::Randomize, none, 0);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, items);
        assert_ne!(zero, items);
        for order in [&a, &c, &zero] {
            let mut s = order.clone();
            s.sort_unstable();
            assert_eq!(s, items);
        }
        assert!(sort_preset(&[], SortPreset::Randomize, none, 1).is_empty());
        assert_eq!(sort_preset(&[4], SortPreset::Randomize, none, 1), [4]);
        // Every position is reachable: element 1 lands in many places over seeds.
        let spots: HashSet<usize> = (0..200)
            .filter_map(|seed| {
                sort_preset(&items, SortPreset::Randomize, none, seed)
                    .iter()
                    .position(|&x| x == 1)
            })
            .collect();
        assert!(spots.len() > 40, "{}", spots.len());
    }

    #[test]
    fn move_selection_up_and_down() {
        let items = [0, 1, 2, 3, 4, 5];
        assert_eq!(
            move_selection(&items, &[3, 4], 1),
            (vec![0, 3, 4, 1, 2, 5], vec![1, 2])
        );
        assert_eq!(
            move_selection(&items, &[1], 4),
            (vec![0, 2, 3, 1, 4, 5], vec![3])
        );
        assert_eq!(
            move_selection(&items, &[4, 5], 0),
            (vec![4, 5, 0, 1, 2, 3], vec![0, 1])
        );
        assert_eq!(
            move_selection(&items, &[0, 2], 6),
            (vec![1, 3, 4, 5, 0, 2], vec![4, 5])
        );
        assert_eq!(
            move_selection(&items, &[0, 2], 600),
            (vec![1, 3, 4, 5, 0, 2], vec![4, 5])
        );
    }

    #[test]
    fn move_selection_inside_or_next_to_itself_keeps_order() {
        let items = [10, 11, 12, 13, 14, 15];
        for to in 2..=5 {
            assert_eq!(
                move_selection(&items, &[2, 3, 4], to),
                (items.to_vec(), vec![2, 3, 4]),
                "to={to}"
            );
        }
        assert_eq!(move_selection(&items, &[0], 0), (items.to_vec(), vec![0]));
        assert_eq!(move_selection(&items, &[5], 6), (items.to_vec(), vec![5]));
        // One step up / down is a real move.
        assert_eq!(
            move_selection(&items, &[2, 3, 4], 1),
            (vec![10, 12, 13, 14, 11, 15], vec![1, 2, 3])
        );
        assert_eq!(
            move_selection(&items, &[2, 3, 4], 6),
            (vec![10, 11, 15, 12, 13, 14], vec![3, 4, 5])
        );
    }

    #[test]
    fn move_scattered_selection_gathers_it() {
        let items = [0, 1, 2, 3, 4, 5];
        assert_eq!(
            move_selection(&items, &[1, 4], 3),
            (vec![0, 2, 1, 4, 3, 5], vec![2, 3])
        );
        assert_eq!(
            move_selection(&items, &[4, 1, 4, 99], 0),
            (vec![1, 4, 0, 2, 3, 5], vec![0, 1])
        );
        assert_eq!(move_selection(&items, &[], 3), (items.to_vec(), vec![]));
        assert_eq!(move_selection(&[], &[0], 0), (vec![], vec![]));
    }

    #[test]
    fn duplicates_compare_paths_like_windows() {
        let keys: HashMap<u32, &str> = [
            (1, "C:\\Music\\a.flac#0"),
            (2, "c:/music/A.FLAC#0"),
            (3, "C:\\Music\\a.flac#1"),
            (4, "C:\\Müzik\\şarkı.flac#0"),
            (5, "C:\\MÜZIK\\ŞARKI.flac#0"),
            (6, "C:\\straße.flac#0"),
            (7, "C:\\STRASSE.flac#0"),
        ]
        .into_iter()
        .collect();
        let key_of = |id: u32| keys.get(&id).map(|k| k.to_string());
        let items = [1, 2, 3, 4, 5, 6, 7, 1, 9, 9, 8];
        assert_eq!(duplicates(&items, key_of), [1, 4, 7, 9]);
        assert!(duplicates(&[], key_of).is_empty());
        // ı (dotless) uppercases to I, so "şarkı" equals "ŞARKI" but not "ŞARKİ".
        let tr = |id: u32| Some(["x\\ŞARKİ#0", "x\\şarkı#0"][id as usize].to_string());
        assert!(duplicates(&[0, 1], tr).is_empty());
    }

    #[test]
    fn crop_removes_unselected() {
        assert_eq!(crop(5, &[1, 3]), [0, 2, 4]);
        assert_eq!(crop(3, &[2, 0, 2]), [1]);
        assert_eq!(crop(3, &[]), [0, 1, 2]);
        assert!(crop(3, &[0, 1, 2, 7]).is_empty());
        assert!(crop(0, &[]).is_empty());
    }

    #[test]
    fn dead_items_ask_once_per_id() {
        let calls = Cell::new(0);
        let exists = |id: u32| {
            calls.set(calls.get() + 1);
            id.is_multiple_of(2)
        };
        assert_eq!(dead(&[1, 2, 3, 4, 3, 1, 2], exists), [0, 2, 4, 5]);
        assert_eq!(calls.get(), 4);
        assert!(dead(&[], |_| false).is_empty());
    }
}

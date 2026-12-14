//! The library filter panel (Faz 32b): cascading value lists ("facets") over the
//! library tracks, such as Genre → Album artist → Album.
//!
//! A [`FacetIndex`] keeps the library tracks in library order and, for each field,
//! the distinct values (grouped like the library tree: the folded, trimmed text,
//! shown in its most frequent spelling) with every track's values. Only values and
//! track positions are kept, never whole rows. [`FacetIndex::cascade`] counts the
//! tracks of every value of list `k` among the tracks the selections of lists
//! `0..k` let through; the tracks every list lets through are the result.
//!
//! The search box (Faz 32c) narrows the tracks list 0 starts from with the
//! library panel's matching: the trimmed, folded text must occur in a track's
//! title or in one of its [`SEARCH_FIELDS`] values ([`FacetIndex::search`]; an
//! index built for it also keeps the folded titles).

use crate::library::db::{split_values, year_of};
use crate::library::query::{fold, fold_into};
use crate::library::track::TrackInfo;
use std::collections::HashMap;

/// At most this many lists (the panel starts with three).
pub const MAX_LISTS: usize = 4;

/// A field a filter list can show.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    /// Multi-value (`a; b`): a track counts under each value.
    Genre,
    /// The album artist, else the artist (as the library tree); multi-value.
    AlbumArtist,
    /// Multi-value.
    Artist,
    /// Multi-value (Faz 32c: the library keeps it from schema version 5 on).
    Composer,
    Album,
    /// The year of the date tag.
    Year,
    Codec,
}

impl Field {
    /// The order of the header menu.
    pub const ALL: [Field; 7] = [
        Field::Genre,
        Field::AlbumArtist,
        Field::Artist,
        Field::Composer,
        Field::Album,
        Field::Year,
        Field::Codec,
    ];

    /// The lists of a new panel.
    pub const DEFAULT: [Field; 3] = [Field::Genre, Field::AlbumArtist, Field::Album];

    /// Name in `state.toml`.
    pub fn key(self) -> &'static str {
        match self {
            Field::Genre => "genre",
            Field::AlbumArtist => "album_artist",
            Field::Artist => "artist",
            Field::Composer => "composer",
            Field::Album => "album",
            Field::Year => "year",
            Field::Codec => "codec",
        }
    }

    /// [`Field::key`], any case, with spaces or dashes for `_`; `date` is the year.
    pub fn parse(s: &str) -> Option<Field> {
        let k = s.trim().to_ascii_lowercase().replace([' ', '-'], "_");
        match k.as_str() {
            "date" => Some(Field::Year),
            "albumartist" => Some(Field::AlbumArtist),
            _ => Field::ALL.into_iter().find(|f| f.key() == k),
        }
    }

    /// A track may have several values.
    pub fn multi(self) -> bool {
        matches!(
            self,
            Field::Genre | Field::AlbumArtist | Field::Artist | Field::Composer
        )
    }
}

/// The fields the search box looks in besides the title (the main fields: the
/// query language's plain words look in the same ones, composer aside).
pub const SEARCH_FIELDS: [Field; 5] = [
    Field::Artist,
    Field::AlbumArtist,
    Field::Album,
    Field::Genre,
    Field::Composer,
];

/// The values one track gives the fields, borrowed from a database row or a
/// [`TrackInfo`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Source<'a> {
    pub artist: &'a str,
    pub album_artist: &'a str,
    pub album: &'a str,
    pub genre: &'a str,
    pub year: Option<i64>,
    pub codec: &'a str,
    pub composer: &'a str,
    /// Only the search looks at it.
    pub title: &'a str,
}

impl<'a> Source<'a> {
    pub fn of(t: &'a TrackInfo) -> Source<'a> {
        Source {
            artist: &t.artist,
            album_artist: &t.album_artist,
            album: &t.album,
            genre: &t.genre,
            year: year_of(&t.date),
            codec: &t.codec,
            composer: &t.composer,
            title: &t.title,
        }
    }

    /// Calls `f` with each value of `field` (trimmed, not empty; none for an
    /// unknown value).
    fn each(&self, field: Field, mut f: impl FnMut(&str)) {
        let single = |s: &str, f: &mut dyn FnMut(&str)| {
            let s = s.trim();
            if !s.is_empty() {
                f(s);
            }
        };
        match field {
            Field::Genre => split_values(self.genre).into_iter().for_each(f),
            Field::Artist => split_values(self.artist).into_iter().for_each(f),
            Field::Composer => split_values(self.composer).into_iter().for_each(f),
            Field::AlbumArtist => {
                let from = if self.album_artist.trim().is_empty() {
                    self.artist
                } else {
                    self.album_artist
                };
                split_values(from).into_iter().for_each(f);
            }
            Field::Album => single(self.album, &mut f),
            Field::Codec => single(self.codec, &mut f),
            Field::Year => {
                if let Some(y) = self.year.filter(|y| *y > 0) {
                    f(&y.to_string());
                }
            }
        }
    }
}

/// A distinct value of a field: its grouping key ([`crate::library::query::fold`]
/// of the trimmed text) and the spelling shown. The empty key is "none" (tracks
/// without the field), with an empty label.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Value {
    pub key: String,
    pub label: String,
}

/// A value of a list with its track count.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FacetValue {
    pub key: String,
    pub label: String,
    pub count: u32,
}

/// One list of a cascade: its field and the keys of the selected values (empty:
/// All, no filter at this level).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Level {
    pub field: Field,
    pub selected: Vec<String>,
}

/// A list as the panel shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListResult {
    pub field: Field,
    /// The values among the tracks the lists above let through, in display order
    /// (natural order, none last).
    pub values: Vec<FacetValue>,
    /// The selected keys found among `values`, in display order (empty: All).
    pub selected: Vec<String>,
    /// Tracks the lists above let through (the All row's count).
    pub tracks: u32,
}

/// The lists of a cascade and the positions (library order) of the tracks every
/// list lets through.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Cascade {
    pub lists: Vec<ListResult>,
    pub result: Vec<u32>,
}

/// The stored spellings of one value with their track counts.
#[derive(Default)]
struct Spellings(Vec<(String, u32)>);

impl Spellings {
    fn add(&mut self, spelling: &str) {
        match self.0.iter_mut().find(|(s, _)| s == spelling) {
            Some(e) => e.1 = e.1.saturating_add(1),
            None => self.0.push((spelling.to_owned(), 1)),
        }
    }

    /// The most frequent spelling, ties going to the first in byte order (as the
    /// library tree picks it).
    fn best(&self) -> &str {
        let mut best: Option<&(String, u32)> = None;
        for e in &self.0 {
            if best.is_none_or(|b| e.1 > b.1 || (e.1 == b.1 && e.0 < b.0)) {
                best = Some(e);
            }
        }
        best.map_or("", |(s, _)| s.as_str())
    }
}

/// One field's values while the tracks are read.
struct ColumnBuilder {
    field: Field,
    lookup: HashMap<String, u32>,
    spellings: Vec<Spellings>,
    starts: Vec<u32>,
    vals: Vec<u32>,
    buf: Vec<u8>,
}

impl ColumnBuilder {
    fn new(field: Field) -> ColumnBuilder {
        ColumnBuilder {
            field,
            lookup: HashMap::new(),
            spellings: Vec::new(),
            starts: Vec::new(),
            vals: Vec::new(),
            buf: Vec::new(),
        }
    }

    /// The index of `value`'s key (a new one when unseen); counts its spelling.
    fn intern(&mut self, value: &str) -> u32 {
        self.buf.clear();
        fold_into(value, &mut self.buf);
        let key = std::str::from_utf8(&self.buf).unwrap_or_default();
        let i = match self.lookup.get(key) {
            Some(&i) => i,
            None => {
                let i = self.spellings.len() as u32;
                self.lookup.insert(key.to_owned(), i);
                self.spellings.push(Spellings::default());
                i
            }
        };
        if let Some(s) = self.spellings.get_mut(i as usize) {
            s.add(value);
        }
        i
    }

    fn push(&mut self, src: &Source) {
        let from = self.vals.len();
        self.starts.push(from as u32);
        let field = self.field;
        src.each(field, |v| {
            let i = self.intern(v);
            self.vals.push(i);
        });
        if self.vals.len() == from {
            let i = self.intern("");
            self.vals.push(i);
        } else if self.vals.len() - from > 1 {
            // `Rock; rock`: one value.
            let seg = &mut self.vals[from..];
            seg.sort_unstable();
            let mut keep = 1;
            for k in 1..seg.len() {
                if seg[k] != seg[keep - 1] {
                    seg[keep] = seg[k];
                    keep += 1;
                }
            }
            self.vals.truncate(from + keep);
        }
    }

    /// Sorts the values (natural order of the shown spelling, none last) and
    /// renumbers the tracks' values to match.
    fn finish(mut self) -> Column {
        self.starts.push(self.vals.len() as u32);
        let mut keys: Vec<(String, u32)> = self.lookup.into_iter().collect();
        keys.sort_unstable_by_key(|(_, i)| *i);
        let values: Vec<Value> = keys
            .into_iter()
            .map(|(key, i)| {
                let label = if key.is_empty() {
                    String::new()
                } else {
                    self.spellings
                        .get(i as usize)
                        .map_or("", Spellings::best)
                        .to_owned()
                };
                Value { key, label }
            })
            .collect();
        let mut order: Vec<usize> = (0..values.len()).collect();
        let sort_keys: Vec<(bool, String)> = values
            .iter()
            .map(|v| {
                let natural = crate::library::tree::natural_sort_key(&v.label)
                    .unwrap_or_else(|| crate::util::text::fold(&v.label));
                (v.key.is_empty(), natural)
            })
            .collect();
        order.sort_by(|&a, &b| {
            sort_keys[a]
                .cmp(&sort_keys[b])
                .then_with(|| values[a].label.cmp(&values[b].label))
                .then_with(|| values[a].key.cmp(&values[b].key))
        });
        let mut new_index = vec![0u32; values.len()];
        for (new, &old) in order.iter().enumerate() {
            new_index[old] = new as u32;
        }
        for v in &mut self.vals {
            *v = new_index[*v as usize];
        }
        let mut slots: Vec<Option<Value>> = values.into_iter().map(Some).collect();
        let values: Vec<Value> = order
            .iter()
            .filter_map(|&old| slots.get_mut(old).and_then(Option::take))
            .collect();
        let lookup = values
            .iter()
            .enumerate()
            .map(|(i, v)| (v.key.clone(), i as u32))
            .collect();
        Column {
            field: self.field,
            values,
            lookup,
            starts: self.starts,
            vals: self.vals,
        }
    }
}

/// One field of a [`FacetIndex`].
struct Column {
    field: Field,
    /// In display order.
    values: Vec<Value>,
    lookup: HashMap<String, u32>,
    /// Track `i`'s values are `vals[starts[i]..starts[i + 1]]` (every track has at
    /// least one, none included).
    starts: Vec<u32>,
    vals: Vec<u32>,
}

impl Column {
    fn of(&self, i: usize) -> &[u32] {
        match (self.starts.get(i), self.starts.get(i + 1)) {
            (Some(&a), Some(&b)) => self.vals.get(a as usize..b as usize).unwrap_or(&[]),
            _ => &[],
        }
    }
}

/// The folded titles of the tracks in one text, each followed by a NUL (the
/// search text never holds one, so a match never spans two titles).
#[derive(Default)]
struct Titles {
    text: String,
    /// Track `i`'s title ends (at its NUL) at byte `ends[i]`.
    ends: Vec<u32>,
}

/// Reads tracks (in library order) into a [`FacetIndex`] for some fields.
pub struct Builder {
    ids: Vec<i64>,
    cols: Vec<ColumnBuilder>,
    /// With the search: the folded titles so far.
    titles: Option<(Vec<u8>, Vec<u32>)>,
}

impl Builder {
    /// For the lists of `fields`; with `search`, for the search box too (the
    /// [`SEARCH_FIELDS`] and the titles).
    pub fn new(fields: &[Field], search: bool) -> Builder {
        let mut cols: Vec<ColumnBuilder> = Vec::new();
        let extra: &[Field] = if search { &SEARCH_FIELDS } else { &[] };
        for &f in fields.iter().chain(extra) {
            if !cols.iter().any(|c| c.field == f) {
                cols.push(ColumnBuilder::new(f));
            }
        }
        Builder {
            ids: Vec::new(),
            cols,
            titles: search.then(Default::default),
        }
    }

    /// The next track (`id`: the database id, or the caller's own number).
    pub fn push(&mut self, id: i64, src: &Source) {
        self.ids.push(id);
        for c in &mut self.cols {
            c.push(src);
        }
        if let Some((text, ends)) = &mut self.titles {
            fold_into(src.title, text);
            ends.push(text.len() as u32);
            text.push(0);
        }
    }

    pub fn finish(self) -> FacetIndex {
        FacetIndex {
            ids: self.ids,
            cols: self.cols.into_iter().map(ColumnBuilder::finish).collect(),
            titles: self.titles.map(|(text, ends)| Titles {
                text: String::from_utf8(text).unwrap_or_default(),
                ends,
            }),
        }
    }
}

/// The library tracks with the values of some fields (see the module docs).
#[derive(Default)]
pub struct FacetIndex {
    ids: Vec<i64>,
    cols: Vec<Column>,
    /// Kept when built for the search.
    titles: Option<Titles>,
}

impl FacetIndex {
    /// `tracks` (id, source) in library order; `search`: see [`Builder::new`].
    pub fn build<'a>(
        tracks: impl IntoIterator<Item = (i64, Source<'a>)>,
        fields: &[Field],
        search: bool,
    ) -> FacetIndex {
        let mut b = Builder::new(fields, search);
        for (id, src) in tracks {
            b.push(id, &src);
        }
        b.finish()
    }

    /// Built for the search box (see [`Builder::new`]).
    pub fn searchable(&self) -> bool {
        self.titles.is_some()
    }

    /// Number of tracks.
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn fields(&self) -> Vec<Field> {
        self.cols.iter().map(|c| c.field).collect()
    }

    /// Every field of `fields` is indexed.
    pub fn has(&self, fields: &[Field]) -> bool {
        fields
            .iter()
            .all(|f| self.cols.iter().any(|c| c.field == *f))
    }

    /// The distinct values of `field` over every track, in display order.
    pub fn values(&self, field: Field) -> &[Value] {
        self.column(field).map_or(&[], |c| c.values.as_slice())
    }

    fn column(&self, field: Field) -> Option<&Column> {
        self.cols.iter().find(|c| c.field == field)
    }

    /// The ids of the tracks at `positions`.
    pub fn ids(&self, positions: &[u32]) -> Vec<i64> {
        positions
            .iter()
            .filter_map(|&p| self.ids.get(p as usize).copied())
            .collect()
    }

    /// The positions of the tracks the search box text lets through: those whose
    /// title or a value of one of the [`SEARCH_FIELDS`] holds the trimmed, folded
    /// `text` (the library panel's matching, Turkish İ/ı folded). `None` for a
    /// blank text (no search). Values of the empty "none" key never match.
    pub fn search(&self, text: &str) -> Option<Vec<u32>> {
        let q = fold(text.trim());
        if q.is_empty() {
            return None;
        }
        let n = self.ids.len();
        let mut hit = vec![false; n];
        if let Some(t) = &self.titles {
            // One pass over every title; positions only grow.
            let mut track = 0usize;
            for (pos, _) in t.text.match_indices(q.as_str()) {
                while t.ends.get(track).is_some_and(|&e| (e as usize) < pos) {
                    track += 1;
                }
                if let Some(h) = hit.get_mut(track) {
                    *h = true;
                }
            }
        }
        // The distinct values are few: match them once, then look tracks up.
        let masks: Vec<(&Column, Vec<bool>)> = SEARCH_FIELDS
            .iter()
            .filter_map(|&f| self.column(f))
            .map(|c| {
                let m = c
                    .values
                    .iter()
                    .map(|v| v.key.contains(q.as_str()))
                    .collect();
                (c, m)
            })
            .collect();
        for (i, h) in hit.iter_mut().enumerate() {
            if !*h {
                *h = masks.iter().any(|(c, m)| {
                    c.of(i)
                        .iter()
                        .any(|&v| m.get(v as usize).copied().unwrap_or(false))
                });
            }
        }
        Some((0..n as u32).filter(|&i| hit[i as usize]).collect())
    }

    /// The lists of `levels` top to bottom: list `k` shows the values of the tracks
    /// the selections of lists `0..k` let through. A selected key that is not among
    /// a list's values is dropped (the selections are kept by value); a list
    /// without a selection (All) lets every track through. A field that is not
    /// indexed gives an empty list that filters nothing.
    pub fn cascade(&self, levels: &[Level]) -> Cascade {
        self.cascade_within(levels, None)
    }

    /// [`FacetIndex::cascade`] over the tracks at `within` (positions in library
    /// order, such as a [`FacetIndex::search`] gave) instead of every track.
    pub fn cascade_within(&self, levels: &[Level], within: Option<&[u32]>) -> Cascade {
        let n = self.ids.len();
        let mut passing: Option<Vec<u32>> = within.map(<[u32]>::to_vec);
        let mut lists = Vec::with_capacity(levels.len());
        for level in levels {
            let tracks = passing.as_ref().map_or(n, Vec::len) as u32;
            let Some(col) = self.column(level.field) else {
                lists.push(ListResult {
                    field: level.field,
                    values: Vec::new(),
                    selected: Vec::new(),
                    tracks,
                });
                continue;
            };
            let mut counts = vec![0u32; col.values.len()];
            let mut count = |i: usize| {
                for &v in col.of(i) {
                    if let Some(c) = counts.get_mut(v as usize) {
                        *c += 1;
                    }
                }
            };
            match &passing {
                None => (0..n).for_each(&mut count),
                Some(p) => p.iter().for_each(|&i| count(i as usize)),
            }
            let mut mask = vec![false; col.values.len()];
            let mut any = false;
            for key in &level.selected {
                if let Some(&i) = col.lookup.get(key.as_str()) {
                    if counts.get(i as usize).is_some_and(|&c| c > 0) {
                        mask[i as usize] = true;
                        any = true;
                    }
                }
            }
            let values: Vec<FacetValue> = col
                .values
                .iter()
                .zip(&counts)
                .filter(|(_, &c)| c > 0)
                .map(|(v, &c)| FacetValue {
                    key: v.key.clone(),
                    label: v.label.clone(),
                    count: c,
                })
                .collect();
            let selected: Vec<String> = col
                .values
                .iter()
                .zip(&mask)
                .filter(|(_, &on)| on)
                .map(|(v, _)| v.key.clone())
                .collect();
            if any {
                let keep = |i: u32| col.of(i as usize).iter().any(|&v| mask[v as usize]);
                passing = Some(match passing.take() {
                    None => (0..n as u32).filter(|&i| keep(i)).collect(),
                    Some(p) => p.into_iter().filter(|&i| keep(i)).collect(),
                });
            }
            lists.push(ListResult {
                field: level.field,
                values,
                selected,
                tracks,
            });
        }
        let result = passing.unwrap_or_else(|| (0..n as u32).collect());
        Cascade { lists, result }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(artist: &str, album_artist: &str, album: &str, genre: &str, date: &str) -> TrackInfo {
        TrackInfo {
            artist: artist.into(),
            album_artist: album_artist.into(),
            album: album.into(),
            genre: genre.into(),
            date: date.into(),
            codec: "FLAC".into(),
            ..Default::default()
        }
    }

    fn index(tracks: &[TrackInfo], fields: &[Field]) -> FacetIndex {
        FacetIndex::build(
            tracks
                .iter()
                .enumerate()
                .map(|(i, t)| (i as i64, Source::of(t))),
            fields,
            true,
        )
    }

    fn level(field: Field, keys: &[&str]) -> Level {
        Level {
            field,
            selected: keys.iter().map(|k| k.to_string()).collect(),
        }
    }

    fn rows(l: &ListResult) -> Vec<(String, u32)> {
        l.values
            .iter()
            .map(|v| (v.label.clone(), v.count))
            .collect()
    }

    fn pairs(v: &[(&str, u32)]) -> Vec<(String, u32)> {
        v.iter().map(|(s, n)| (s.to_string(), *n)).collect()
    }

    fn library() -> Vec<TrackInfo> {
        vec![
            track("Ana", "", "First", "Rock; Jazz", "1999"),
            track("Ana", "", "First", "Rock", "1999"),
            track("Ben", "Ben", "Second", "jazz", "2001-04-02"),
            track("Cem feat. Ana", "Cem", "Third", "", ""),
            track("Cem", "Cem", "Third", "Pop;Rock", "2003"),
            track("", "", "", "Pop", ""),
        ]
    }

    #[test]
    fn multi_value_tags_count_under_each_value_and_none_comes_last() {
        let t = library();
        let ix = index(&t, &Field::DEFAULT);
        let c = ix.cascade(&[
            level(Field::Genre, &[]),
            level(Field::AlbumArtist, &[]),
            level(Field::Album, &[]),
        ]);
        // "Rock; Jazz" counts under both; "jazz" groups with "Jazz" (most frequent
        // spelling: a tie, so the first in byte order); the empty genre is last.
        assert_eq!(
            rows(&c.lists[0]),
            pairs(&[("Jazz", 2), ("Pop", 2), ("Rock", 3), ("", 1)])
        );
        assert_eq!(c.lists[0].tracks, 6);
        // The album artist falls back to the artist.
        assert_eq!(
            rows(&c.lists[1]),
            pairs(&[("Ana", 2), ("Ben", 1), ("Cem", 2), ("", 1)])
        );
        assert_eq!(
            rows(&c.lists[2]),
            pairs(&[("First", 2), ("Second", 1), ("Third", 2), ("", 1)])
        );
        assert_eq!(c.result, vec![0, 1, 2, 3, 4, 5]);
        assert!(c.lists.iter().all(|l| l.selected.is_empty()));
    }

    #[test]
    fn selections_narrow_the_lists_below() {
        let t = library();
        let ix = index(&t, &Field::DEFAULT);
        let c = ix.cascade(&[
            level(Field::Genre, &["rock"]),
            level(Field::AlbumArtist, &[]),
            level(Field::Album, &[]),
        ]);
        assert_eq!(c.lists[0].selected, vec!["rock".to_string()]);
        assert_eq!(c.lists[1].tracks, 3);
        assert_eq!(rows(&c.lists[1]), pairs(&[("Ana", 2), ("Cem", 1)]));
        assert_eq!(rows(&c.lists[2]), pairs(&[("First", 2), ("Third", 1)]));
        assert_eq!(c.result, vec![0, 1, 4]);
        // Two genres: the union; a second level narrows further.
        let c = ix.cascade(&[
            level(Field::Genre, &["rock", "pop"]),
            level(Field::AlbumArtist, &["cem", ""]),
            level(Field::Album, &[]),
        ]);
        assert_eq!(c.lists[0].selected, vec!["pop", "rock"]);
        assert_eq!(c.lists[1].selected, vec!["cem", ""]);
        assert_eq!(c.result, vec![4, 5]);
        assert_eq!(rows(&c.lists[2]), pairs(&[("Third", 1), ("", 1)]));
        assert_eq!(ix.ids(&c.result), vec![4, 5]);
    }

    #[test]
    fn selections_are_kept_by_value_where_they_still_exist() {
        let t = library();
        let ix = index(&t, &Field::DEFAULT);
        // Ben is not among the rock tracks: dropped; Ana stays.
        let c = ix.cascade(&[
            level(Field::Genre, &["rock"]),
            level(Field::AlbumArtist, &["ben", "ana"]),
            level(Field::Album, &["first", "second"]),
        ]);
        assert_eq!(c.lists[1].selected, vec!["ana"]);
        assert_eq!(c.lists[2].selected, vec!["first"]);
        assert_eq!(c.result, vec![0, 1]);
        // An unknown key alone: no filter at that level.
        let c = ix.cascade(&[level(Field::Genre, &["metal"])]);
        assert!(c.lists[0].selected.is_empty());
        assert_eq!(c.result.len(), 6);
        // Every value selected lets every track through, as All does.
        let all: Vec<String> = ix
            .values(Field::Genre)
            .iter()
            .map(|v| v.key.clone())
            .collect();
        let c = ix.cascade(&[Level {
            field: Field::Genre,
            selected: all,
        }]);
        assert_eq!(c.result.len(), 6);
    }

    #[test]
    fn values_group_by_folded_text_and_show_the_most_frequent_spelling() {
        let t = vec![
            track("the band", "", "A", "", ""),
            track("The Band", "", "A", "", ""),
            track(" The Band ", "", "A", "", ""),
            track("İzmir Trio", "", "A", "", ""),
            track("izmir trio", "", "A", "", ""),
            track("IZMIR TRIO", "", "A", "", ""),
            track("Album 10", "", "A", "", ""),
            track("Album 9", "", "A", "", ""),
        ];
        let ix = index(&t, &[Field::Artist]);
        let labels: Vec<&str> = ix
            .values(Field::Artist)
            .iter()
            .map(|v| v.label.as_str())
            .collect();
        // Natural order: 9 before 10. The Band: "The Band" twice (trimmed).
        assert_eq!(
            labels,
            vec!["Album 9", "Album 10", "IZMIR TRIO", "The Band"]
        );
        assert_eq!(ix.values(Field::Artist)[3].key, "the band");
    }

    #[test]
    fn years_codecs_and_fields_that_are_not_indexed() {
        let mut t = library();
        t[5].codec = "MP3".into();
        // Without the search (which indexes the main fields too).
        let ix = FacetIndex::build(
            t.iter().enumerate().map(|(i, t)| (i as i64, Source::of(t))),
            &[Field::Year, Field::Codec],
            false,
        );
        let c = ix.cascade(&[
            level(Field::Year, &[]),
            level(Field::Codec, &[]),
            level(Field::Genre, &["rock"]),
        ]);
        assert_eq!(
            rows(&c.lists[0]),
            pairs(&[("1999", 2), ("2001", 1), ("2003", 1), ("", 2)])
        );
        assert_eq!(rows(&c.lists[1]), pairs(&[("FLAC", 5), ("MP3", 1)]));
        // Genre is not in this index: an empty list, no filter.
        assert!(c.lists[2].values.is_empty());
        assert_eq!(c.result.len(), 6);
        assert!(ix.has(&[Field::Codec, Field::Year]));
        assert!(!ix.has(&[Field::Genre]));
    }

    #[test]
    fn field_names_round_trip() {
        for f in Field::ALL {
            assert_eq!(Field::parse(f.key()), Some(f));
        }
        assert_eq!(Field::parse(" Album Artist "), Some(Field::AlbumArtist));
        assert_eq!(Field::parse("DATE"), Some(Field::Year));
        assert_eq!(Field::parse("Composer"), Some(Field::Composer));
        assert_eq!(Field::parse("mood"), None);
        assert!(Field::Genre.multi() && !Field::Album.multi());
        assert!(Field::Composer.multi());
    }

    #[test]
    fn an_empty_library_gives_empty_lists() {
        let ix = index(&[], &Field::DEFAULT);
        let c = ix.cascade(&[level(Field::Genre, &["rock"]), level(Field::Album, &[])]);
        assert!(ix.is_empty());
        assert!(c.lists.iter().all(|l| l.values.is_empty() && l.tracks == 0));
        assert!(c.result.is_empty());
    }

    /// Small deterministic generator (no `rand` dependency).
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self, n: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) % n as u64) as usize
        }
    }

    /// The values a track has for `field`, by key, the slow way.
    fn keys_of(t: &TrackInfo, field: Field) -> Vec<String> {
        let mut out = Vec::new();
        Source::of(t).each(field, |v| out.push(crate::library::query::fold(v)));
        out.sort();
        out.dedup();
        if out.is_empty() {
            out.push(String::new());
        }
        out
    }

    #[test]
    fn cascades_match_a_brute_force_filter() {
        let names = [
            "Rock", "rock ", "Jazz", "Pop", "", "Ça Va", "ça va", "Blues",
        ];
        let mut rng = Lcg(7);
        let mut tracks = Vec::new();
        for i in 0..400 {
            let pick = |rng: &mut Lcg| names[rng.next(names.len())].to_string();
            let genre = match rng.next(4) {
                0 => format!("{}; {}", pick(&mut rng), pick(&mut rng)),
                _ => pick(&mut rng),
            };
            let date = match rng.next(3) {
                0 => String::new(),
                k => format!("{}", 1990 + k * 7 + i % 3),
            };
            tracks.push(track(
                &pick(&mut rng),
                &pick(&mut rng),
                &pick(&mut rng),
                &genre,
                &date,
            ));
        }
        let fields = [Field::Genre, Field::AlbumArtist, Field::Year, Field::Album];
        let ix = index(&tracks, &fields);
        for round in 0..200 {
            let levels: Vec<Level> = fields
                .iter()
                .take(1 + round % fields.len())
                .map(|&f| {
                    let vals = ix.values(f);
                    let n = rng.next(3);
                    let selected = (0..n)
                        .filter_map(|_| vals.get(rng.next(vals.len().max(1))))
                        .map(|v| v.key.clone())
                        .collect();
                    Level { field: f, selected }
                })
                .collect();
            let c = ix.cascade(&levels);
            // Brute force: the same cascade over the tracks themselves.
            let mut passing: Vec<usize> = (0..tracks.len()).collect();
            for (k, l) in levels.iter().enumerate() {
                let mut counts: HashMap<String, u32> = HashMap::new();
                for &i in &passing {
                    for key in keys_of(&tracks[i], l.field) {
                        *counts.entry(key).or_default() += 1;
                    }
                }
                let got: HashMap<String, u32> = c.lists[k]
                    .values
                    .iter()
                    .map(|v| (v.key.clone(), v.count))
                    .collect();
                assert_eq!(got, counts, "round {round} list {k}");
                assert_eq!(c.lists[k].tracks as usize, passing.len());
                let sel: Vec<&String> = l
                    .selected
                    .iter()
                    .filter(|key| counts.contains_key(*key))
                    .collect();
                if !sel.is_empty() {
                    passing.retain(|&i| {
                        keys_of(&tracks[i], l.field)
                            .iter()
                            .any(|key| sel.contains(&key))
                    });
                }
            }
            let got: Vec<usize> = c.result.iter().map(|&p| p as usize).collect();
            assert_eq!(got, passing, "round {round}");
        }
    }

    #[test]
    fn composers_are_a_multi_value_field() {
        let mut t = library();
        t[0].composer = "Lennon; McCartney".into();
        t[1].composer = "lennon".into();
        t[2].composer = "Bach".into();
        let ix = index(&t, &[Field::Composer, Field::Album]);
        let c = ix.cascade(&[level(Field::Composer, &[]), level(Field::Album, &[])]);
        assert_eq!(
            rows(&c.lists[0]),
            pairs(&[("Bach", 1), ("Lennon", 2), ("McCartney", 1), ("", 3)])
        );
        let c = ix.cascade(&[
            level(Field::Composer, &["lennon"]),
            level(Field::Album, &[]),
        ]);
        assert_eq!(c.result, vec![0, 1]);
        assert_eq!(rows(&c.lists[1]), pairs(&[("First", 2)]));
        // The search looks in composers too.
        assert_eq!(ix.search("mccart"), Some(vec![0]));
    }

    #[test]
    fn the_search_narrows_what_list_zero_starts_from() {
        let mut t = library();
        t[0].title = "Harbour Lights".into();
        t[3].title = "İzmir Gecesi".into();
        t[4].composer = "Halvard Trio".into();
        let ix = index(&t, &Field::DEFAULT);
        assert!(ix.searchable());
        // Blank: no search at all.
        assert_eq!(ix.search("  "), None);
        // Title, artist (folded, Turkish İ/ı), album, genre, composer.
        assert_eq!(ix.search(" HARBOUR "), Some(vec![0]));
        assert_eq!(ix.search("izmir"), Some(vec![3]));
        assert_eq!(ix.search("IZMIR GEC"), Some(vec![3]));
        assert_eq!(ix.search("cem"), Some(vec![3, 4]));
        assert_eq!(ix.search("secon"), Some(vec![2]));
        assert_eq!(ix.search("JAZZ"), Some(vec![0, 2]));
        assert_eq!(ix.search("halvard"), Some(vec![4]));
        assert_eq!(ix.search("nothing like it"), Some(vec![]));
        // The "none" value never matches its label.
        assert_eq!(ix.search("no genre"), Some(vec![]));
        let within = ix.search("rock");
        let c = ix.cascade_within(
            &[
                level(Field::Genre, &[]),
                level(Field::AlbumArtist, &["cem"]),
                level(Field::Album, &[]),
            ],
            within.as_deref(),
        );
        assert_eq!(c.lists[0].tracks, 3);
        assert_eq!(
            rows(&c.lists[0]),
            pairs(&[("Jazz", 1), ("Pop", 1), ("Rock", 3)])
        );
        assert_eq!(c.lists[1].selected, vec!["cem"]);
        assert_eq!(c.result, vec![4]);
        // Nothing found: empty lists, nothing through.
        let c = ix.cascade_within(&[level(Field::Genre, &[])], Some(&[]));
        assert!(c.lists[0].values.is_empty() && c.lists[0].tracks == 0);
        assert!(c.result.is_empty());
        // An index built without the search still answers from its columns.
        let plain = FacetIndex::build(
            t.iter().enumerate().map(|(i, t)| (i as i64, Source::of(t))),
            &[Field::Genre],
            false,
        );
        assert!(!plain.searchable());
        assert_eq!(plain.search("harbour"), Some(vec![]));
    }

    /// Whether the search box text `q` (trimmed, folded) lets `t` through, the
    /// slow way: the title or any single value of the main fields holds it.
    fn found_by(t: &TrackInfo, q: &str) -> bool {
        let q = crate::library::query::fold(q.trim());
        let has = |s: &str| crate::library::query::fold(s).contains(&q);
        has(&t.title)
            || has(t.album.trim())
            || [&t.artist, &t.album_artist, &t.genre, &t.composer]
                .iter()
                .any(|f| split_values(f).into_iter().any(has))
    }

    #[test]
    fn searches_match_a_brute_force_filter() {
        let words = [
            "Rock",
            "ROCK n roll",
            "Jazz",
            "İzmir",
            "izmir trio",
            "Ça Va",
            "",
            " ",
            "Blue",
            "Bluegrass",
            "Straße",
            "Bach",
            "Lennon; McCartney",
            "a",
        ];
        let mut rng = Lcg(11);
        let pick = |rng: &mut Lcg| words[rng.next(words.len())].to_string();
        let tracks: Vec<TrackInfo> = (0..300)
            .map(|_| TrackInfo {
                title: format!("{} {}", pick(&mut rng), pick(&mut rng)),
                artist: pick(&mut rng),
                album_artist: pick(&mut rng),
                album: pick(&mut rng),
                genre: match rng.next(3) {
                    0 => format!("{}; {}", pick(&mut rng), pick(&mut rng)),
                    _ => pick(&mut rng),
                },
                composer: pick(&mut rng),
                date: "2001".into(),
                codec: "FLAC".into(),
                ..TrackInfo::default()
            })
            .collect();
        let ix = index(&tracks, &[Field::Year, Field::Genre]);
        let queries = [
            "rock",
            "ROCK N",
            "izmir",
            "IZMIR",
            "ızmır",
            "ça",
            "CA VA",
            "blue",
            "grass",
            "strasse",
            "ß",
            "bach",
            "lennon",
            "mccartney",
            "a",
            "  a  ",
            "rock rock",
            "x",
            "n r",
        ];
        for q in queries {
            let got = ix.search(q).unwrap_or_else(|| panic!("{q:?} is a search"));
            let want: Vec<u32> = (0..tracks.len() as u32)
                .filter(|&i| found_by(&tracks[i as usize], q))
                .collect();
            assert_eq!(got, want, "{q:?}");
            // The lists start from those tracks.
            let c = ix.cascade_within(&[level(Field::Genre, &[])], Some(&got));
            assert_eq!(c.lists[0].tracks as usize, want.len(), "{q:?}");
            assert_eq!(c.result, want, "{q:?}");
            let counted: u32 = want
                .iter()
                .map(|&i| keys_of(&tracks[i as usize], Field::Genre).len() as u32)
                .sum();
            let listed: u32 = c.lists[0].values.iter().map(|v| v.count).sum();
            assert_eq!(listed, counted, "{q:?}");
        }
    }
}

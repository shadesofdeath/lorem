//! The albums of the album grid (Faz 35): the library tracks grouped the way
//! the library tree groups albums — the trimmed, folded album artist (the
//! artist when it is empty) and the trimmed, folded album title — each shown in
//! its most frequent spelling. Tracks without an album share one tile
//! ([`NO_ALBUM`]).
//!
//! An [`AlbumIndex`] is read on the library's reader thread (the demo builds
//! one from the track store). It keeps the albums ([`AlbumList`], shared with
//! the UI through an `Arc`, with their four display orders computed once) and,
//! for the reader only, which tracks belong to which album, so the filter
//! panel's result can be turned into albums ([`AlbumIndex::albums_of`]) and the
//! selected albums into tracks ([`AlbumIndex::track_ids`]).

use crate::library::db::year_of;
use crate::library::query::fold_into;
use crate::library::track::TrackInfo;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

/// The key of the tile holding the tracks without an album (those tracks have
/// no art key either). A real album's key is its album art cache key
/// ([`crate::art::cache::key`]).
pub const NO_ALBUM: u64 = 0;

/// The orders of the grid (its context menu › Sort by).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Hash)]
pub enum Sort {
    /// Album title, then album artist.
    #[default]
    Album,
    /// Album artist, then year (oldest first), then album title.
    Artist,
    /// Year, oldest first (albums without one last), then album artist.
    Year,
    /// Date added, newest first.
    Added,
}

impl Sort {
    pub const ALL: [Sort; 4] = [Sort::Album, Sort::Artist, Sort::Year, Sort::Added];

    /// Name in `state.toml`.
    pub fn key(self) -> &'static str {
        match self {
            Sort::Album => "album",
            Sort::Artist => "album_artist",
            Sort::Year => "year",
            Sort::Added => "added",
        }
    }

    /// [`Sort::key`] in any case; `artist` and `date_added` are understood too.
    pub fn parse(s: &str) -> Option<Sort> {
        let k = s.trim().to_ascii_lowercase().replace([' ', '-'], "_");
        match k.as_str() {
            "artist" | "albumartist" => Some(Sort::Artist),
            "date_added" => Some(Sort::Added),
            _ => Sort::ALL.into_iter().find(|o| o.key() == k),
        }
    }

    fn index(self) -> usize {
        match self {
            Sort::Album => 0,
            Sort::Artist => 1,
            Sort::Year => 2,
            Sort::Added => 3,
        }
    }
}

/// One tile of the grid.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Album {
    /// [`NO_ALBUM`] for the tracks without an album, else the album art cache key.
    pub key: u64,
    /// As shown; empty for [`NO_ALBUM`].
    pub title: String,
    /// The album artist (the artist when it is empty) as shown.
    pub artist: String,
    /// The earliest year of its tracks (0: none has one).
    pub year: u32,
    /// The latest date added of its tracks (Unix seconds).
    pub added: i64,
    pub tracks: u32,
    /// Its first track's file (library order): where the cover is looked for.
    pub path: String,
}

impl Album {
    pub fn is_none(&self) -> bool {
        self.key == NO_ALBUM && self.title.is_empty()
    }
}

/// The albums with their display orders.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct AlbumList {
    pub albums: Vec<Album>,
    /// Album indices in each [`Sort`]'s order.
    orders: [Vec<u32>; 4],
}

impl AlbumList {
    pub fn len(&self) -> usize {
        self.albums.len()
    }

    pub fn is_empty(&self) -> bool {
        self.albums.is_empty()
    }

    pub fn get(&self, i: u32) -> Option<&Album> {
        self.albums.get(i as usize)
    }

    /// Every album's index in `sort` order.
    pub fn order(&self, sort: Sort) -> &[u32] {
        &self.orders[sort.index()]
    }

    /// The albums to show in `sort` order: all of them, or only those of
    /// `member` (album indices, any order).
    pub fn shown(&self, sort: Sort, member: Option<&[u32]>) -> Vec<u32> {
        let order = self.order(sort);
        match member {
            None => order.to_vec(),
            Some(m) => {
                let mut keep = vec![false; self.albums.len()];
                for &i in m {
                    if let Some(k) = keep.get_mut(i as usize) {
                        *k = true;
                    }
                }
                order
                    .iter()
                    .copied()
                    .filter(|&i| keep.get(i as usize).copied().unwrap_or(false))
                    .collect()
            }
        }
    }

    /// The albums from `albums` (in any order) with their orders computed.
    pub fn new(albums: Vec<Album>) -> AlbumList {
        let n = albums.len();
        let natural = |s: &str| {
            crate::library::tree::natural_sort_key(s).unwrap_or_else(|| crate::util::text::fold(s))
        };
        let titles: Vec<String> = albums.iter().map(|a| natural(&a.title)).collect();
        let artists: Vec<String> = albums.iter().map(|a| natural(&a.artist)).collect();
        let by = |cmp: &dyn Fn(usize, usize) -> Ordering| {
            let mut o: Vec<u32> = (0..n as u32).collect();
            o.sort_by(|&a, &b| {
                let (a, b) = (a as usize, b as usize);
                // The tile of the tracks without an album comes last in every order.
                albums[a]
                    .is_none()
                    .cmp(&albums[b].is_none())
                    .then_with(|| cmp(a, b))
                    .then_with(|| albums[a].key.cmp(&albums[b].key))
            });
            o
        };
        let title = |a: usize, b: usize| {
            albums[a]
                .title
                .is_empty()
                .cmp(&albums[b].title.is_empty())
                .then_with(|| titles[a].cmp(&titles[b]))
                .then_with(|| albums[a].title.cmp(&albums[b].title))
        };
        let artist = |a: usize, b: usize| {
            albums[a]
                .artist
                .is_empty()
                .cmp(&albums[b].artist.is_empty())
                .then_with(|| artists[a].cmp(&artists[b]))
                .then_with(|| albums[a].artist.cmp(&albums[b].artist))
        };
        // Oldest first, albums without a year after those with one.
        let year = |a: usize, b: usize| {
            let (x, y) = (albums[a].year, albums[b].year);
            (x == 0).cmp(&(y == 0)).then(x.cmp(&y))
        };
        let orders = [
            by(&|a, b| title(a, b).then_with(|| artist(a, b))),
            by(&|a, b| {
                artist(a, b)
                    .then_with(|| year(a, b))
                    .then_with(|| title(a, b))
            }),
            by(&|a, b| {
                year(a, b)
                    .then_with(|| artist(a, b))
                    .then_with(|| title(a, b))
            }),
            by(&|a, b| {
                albums[b]
                    .added
                    .cmp(&albums[a].added)
                    .then_with(|| artist(a, b))
                    .then_with(|| title(a, b))
            }),
        ];
        AlbumList { albums, orders }
    }
}

/// What one track gives the grid, borrowed from a database row or a
/// [`TrackInfo`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AlbumSource<'a> {
    pub artist: &'a str,
    pub album_artist: &'a str,
    pub album: &'a str,
    pub year: Option<i64>,
    pub added: i64,
    pub path: &'a str,
}

impl<'a> AlbumSource<'a> {
    pub fn of(t: &'a TrackInfo) -> AlbumSource<'a> {
        AlbumSource {
            artist: &t.artist,
            album_artist: &t.album_artist,
            album: &t.album,
            year: year_of(&t.date),
            added: t.added,
            path: &t.path,
        }
    }
}

/// The stored spellings of a value with their track counts.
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
    /// library tree and the filter panel pick it).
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

/// One album while the tracks are read.
#[derive(Default)]
struct Acc {
    titles: Spellings,
    artists: Spellings,
    year: u32,
    added: i64,
    tracks: u32,
    path: String,
    none: bool,
}

/// Reads tracks (in library order) into an [`AlbumIndex`].
#[derive(Default)]
pub struct Builder {
    lookup: HashMap<String, u32>,
    acc: Vec<Acc>,
    /// Per track (position): its id and album.
    ids: Vec<i64>,
    album_of: Vec<u32>,
    buf: Vec<u8>,
}

impl Builder {
    pub fn new() -> Builder {
        Builder::default()
    }

    /// The next track (`id`: the database id, or the caller's own number).
    pub fn push(&mut self, id: i64, src: &AlbumSource) {
        let album = src.album.trim();
        let artist = match src.album_artist.trim() {
            "" => src.artist.trim(),
            a => a,
        };
        self.buf.clear();
        if !album.is_empty() {
            fold_into(artist, &mut self.buf);
            // A unit separator: never part of a folded name.
            self.buf.push(0x1F);
            fold_into(album, &mut self.buf);
        }
        let key = std::str::from_utf8(&self.buf).unwrap_or_default();
        let i = match self.lookup.get(key) {
            Some(&i) => i,
            None => {
                let i = self.acc.len() as u32;
                self.lookup.insert(key.to_owned(), i);
                self.acc.push(Acc {
                    none: album.is_empty(),
                    path: src.path.to_owned(),
                    ..Acc::default()
                });
                i
            }
        };
        if let Some(a) = self.acc.get_mut(i as usize) {
            a.tracks = a.tracks.saturating_add(1);
            if !a.none {
                a.titles.add(album);
                a.artists.add(artist);
            }
            if let Some(y) = src.year.filter(|y| *y > 0 && *y <= u32::MAX as i64) {
                let y = y as u32;
                if a.year == 0 || y < a.year {
                    a.year = y;
                }
            }
            a.added = a.added.max(src.added);
        }
        self.ids.push(id);
        self.album_of.push(i);
    }

    pub fn finish(self) -> AlbumIndex {
        let albums: Vec<Album> = self
            .acc
            .iter()
            .map(|a| {
                let (title, artist) = if a.none {
                    (String::new(), String::new())
                } else {
                    (a.titles.best().to_owned(), a.artists.best().to_owned())
                };
                let key = if a.none {
                    NO_ALBUM
                } else {
                    // The cover cache's key; a hash that happens to be 0 moves aside.
                    match crate::art::cache::key(&artist, &title) {
                        NO_ALBUM => 1,
                        k => k,
                    }
                };
                Album {
                    key,
                    title,
                    artist,
                    year: a.year,
                    added: a.added,
                    tracks: a.tracks,
                    path: a.path.clone(),
                }
            })
            .collect();
        let n = albums.len();
        // Positions of each album's tracks, in library order.
        let mut starts = vec![0u32; n + 1];
        for &a in &self.album_of {
            starts[a as usize + 1] += 1;
        }
        for i in 0..n {
            starts[i + 1] += starts[i];
        }
        let mut fill = starts.clone();
        let mut tracks = vec![0u32; self.album_of.len()];
        for (pos, &a) in self.album_of.iter().enumerate() {
            let slot = &mut fill[a as usize];
            tracks[*slot as usize] = pos as u32;
            *slot += 1;
        }
        let mut by_id: Vec<u32> = (0..self.ids.len() as u32).collect();
        by_id.sort_unstable_by_key(|&p| self.ids[p as usize]);
        let mut by_key: Vec<(u64, u32)> = albums
            .iter()
            .enumerate()
            .map(|(i, a)| (a.key, i as u32))
            .collect();
        by_key.sort_unstable();
        AlbumIndex {
            list: Arc::new(AlbumList::new(albums)),
            starts,
            tracks,
            ids: self.ids,
            album_of: self.album_of,
            by_id,
            by_key,
        }
    }
}

/// The library's albums and which tracks they hold (see the module docs).
#[derive(Default)]
pub struct AlbumIndex {
    pub list: Arc<AlbumList>,
    /// Album `a`'s track positions are `tracks[starts[a]..starts[a + 1]]`.
    starts: Vec<u32>,
    tracks: Vec<u32>,
    /// Per position: the track's id and album.
    ids: Vec<i64>,
    album_of: Vec<u32>,
    /// Positions sorted by id.
    by_id: Vec<u32>,
    /// (key, album) sorted.
    by_key: Vec<(u64, u32)>,
}

impl AlbumIndex {
    /// `tracks` (id, source) in library order.
    pub fn build<'a>(tracks: impl IntoIterator<Item = (i64, AlbumSource<'a>)>) -> AlbumIndex {
        let mut b = Builder::new();
        for (id, src) in tracks {
            b.push(id, &src);
        }
        b.finish()
    }

    /// Number of tracks.
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// The albums (ascending indices into [`AlbumIndex::list`]) holding at least
    /// one of the tracks `ids` (ids the index does not know are passed over).
    pub fn albums_of(&self, ids: &[i64]) -> Vec<u32> {
        let mut hit = vec![false; self.list.len()];
        for id in ids {
            let found = self
                .by_id
                .binary_search_by_key(id, |&p| self.ids[p as usize]);
            if let Ok(k) = found {
                let pos = self.by_id[k] as usize;
                if let Some(h) = self
                    .album_of
                    .get(pos)
                    .and_then(|&a| hit.get_mut(a as usize))
                {
                    *h = true;
                }
            }
        }
        hit.iter()
            .enumerate()
            .filter(|(_, h)| **h)
            .map(|(i, _)| i as u32)
            .collect()
    }

    /// The ids of the tracks of the albums with `keys`, in library order.
    pub fn track_ids(&self, keys: &[u64]) -> Vec<i64> {
        let mut positions: Vec<u32> = Vec::new();
        let mut keys = keys.to_vec();
        keys.sort_unstable();
        keys.dedup();
        for key in keys {
            let from = self.by_key.partition_point(|(k, _)| *k < key);
            for &(k, a) in &self.by_key[from..] {
                if k != key {
                    break;
                }
                let (s, e) = (self.starts[a as usize], self.starts[a as usize + 1]);
                positions.extend_from_slice(&self.tracks[s as usize..e as usize]);
            }
        }
        positions.sort_unstable();
        positions
            .into_iter()
            .filter_map(|p| self.ids.get(p as usize).copied())
            .collect()
    }

    /// Bytes the index holds besides the shared album list (for the RAM notes).
    pub fn reader_bytes(&self) -> usize {
        self.starts.len() * 4
            + self.tracks.len() * 4
            + self.ids.len() * 8
            + self.album_of.len() * 4
            + self.by_id.len() * 4
            + self.by_key.len() * 16
    }
}

/// Bytes of an album list (strings included), for the RAM notes.
pub fn list_bytes(l: &AlbumList) -> usize {
    let strings: usize = l
        .albums
        .iter()
        .map(|a| a.title.capacity() + a.artist.capacity() + a.path.capacity())
        .sum();
    l.albums.len() * (std::mem::size_of::<Album>() + 4 * 4) + strings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src<'a>(
        artist: &'a str,
        album_artist: &'a str,
        album: &'a str,
        year: Option<i64>,
        added: i64,
        path: &'a str,
    ) -> AlbumSource<'a> {
        AlbumSource {
            artist,
            album_artist,
            album,
            year,
            added,
            path,
        }
    }

    /// A small library in library order: two spellings of one album, an album
    /// whose artist stands in for a missing album artist, the same title by two
    /// artists, Turkish dotted / dotless I, tracks without an album.
    fn sample() -> AlbumIndex {
        let rows = vec![
            (
                10,
                src("Aster Lane", "", "Porch Light", Some(2017), 500, "a\\1"),
            ),
            (
                11,
                src("Aster Lane", "", "porch light", Some(2016), 900, "a\\2"),
            ),
            (12, src("Aster Lane", "", "Porch Light ", None, 100, "a\\3")),
            (
                20,
                src("Guest", "Halvard Trio", "Live", Some(2020), 300, "h\\1"),
            ),
            (
                21,
                src("Other", "Halvard Trio", "Live", Some(2019), 300, "h\\2"),
            ),
            (30, src("İlse", "", "Işık", Some(2001), 50, "i\\1")),
            (31, src("ilse", "", "ışık", None, 60, "i\\2")),
            (40, src("Mara Velden", "", "Live", None, 700, "m\\1")),
            (50, src("Nobody", "", "", Some(1999), 1000, "x\\1")),
            (51, src("Somebody", "", "  ", None, 10, "x\\2")),
        ];
        AlbumIndex::build(rows)
    }

    fn titles(l: &AlbumList, sort: Sort) -> Vec<String> {
        l.order(sort)
            .iter()
            .filter_map(|&i| l.get(i))
            .map(|a| format!("{}|{}", a.artist, a.title))
            .collect()
    }

    #[test]
    fn albums_group_like_the_library_tree() {
        let ix = sample();
        let l = &ix.list;
        assert_eq!(ix.len(), 10);
        assert_eq!(l.len(), 5, "{:?}", l.albums);
        let porch = &l.albums[0];
        // The most frequent spelling ("Porch Light" twice once trimmed).
        assert_eq!(porch.title, "Porch Light");
        assert_eq!(porch.artist, "Aster Lane");
        assert_eq!((porch.tracks, porch.year, porch.added), (3, 2016, 900));
        assert_eq!(porch.path, "a\\1");
        assert_eq!(
            porch.key,
            crate::art::cache::key("Aster Lane", "Porch Light")
        );
        // The album artist groups the tracks, whatever their artists.
        let live = &l.albums[1];
        assert_eq!((live.artist.as_str(), live.tracks), ("Halvard Trio", 2));
        // Turkish I folds: one album.
        let isik = &l.albums[2];
        assert_eq!(isik.tracks, 2);
        assert_eq!(isik.key, crate::art::cache::key("ilse", "ışık"));
        // The same title by another artist is another album.
        assert_eq!(l.albums[3].artist, "Mara Velden");
        // Tracks without an album (blank counts as none) share one tile.
        let none = &l.albums[4];
        assert!(none.is_none());
        assert_eq!((none.key, none.tracks, none.year), (NO_ALBUM, 2, 1999));
        assert_eq!(none.title, "");
    }

    #[test]
    fn the_four_orders() {
        let ix = sample();
        let l = &ix.list;
        assert_eq!(
            titles(l, Sort::Album),
            [
                "ilse|Işık",
                "Halvard Trio|Live",
                "Mara Velden|Live",
                "Aster Lane|Porch Light",
                "|"
            ]
        );
        assert_eq!(
            titles(l, Sort::Artist),
            [
                "Aster Lane|Porch Light",
                "Halvard Trio|Live",
                "ilse|Işık",
                "Mara Velden|Live",
                "|"
            ]
        );
        // Oldest first; no year after the years; the no-album tile last.
        assert_eq!(
            titles(l, Sort::Year),
            [
                "ilse|Işık",
                "Aster Lane|Porch Light",
                "Halvard Trio|Live",
                "Mara Velden|Live",
                "|"
            ]
        );
        // Newest first.
        assert_eq!(
            titles(l, Sort::Added),
            [
                "Aster Lane|Porch Light",
                "Mara Velden|Live",
                "Halvard Trio|Live",
                "ilse|Işık",
                "|"
            ]
        );
        // Numbers sort naturally.
        let list = AlbumList::new(
            ["Vol 10", "Vol 2", "vol 1"]
                .iter()
                .enumerate()
                .map(|(i, t)| Album {
                    key: i as u64 + 1,
                    title: t.to_string(),
                    artist: "A".into(),
                    ..Album::default()
                })
                .collect(),
        );
        assert_eq!(
            titles(&list, Sort::Album),
            ["A|vol 1", "A|Vol 2", "A|Vol 10"]
        );
    }

    #[test]
    fn members_and_tracks() {
        let ix = sample();
        let l = &ix.list;
        // Tracks of the filter panel's result → their albums.
        assert_eq!(ix.albums_of(&[21, 51, 999]), vec![1, 4]);
        assert_eq!(ix.albums_of(&[]), Vec::<u32>::new());
        let shown = l.shown(Sort::Album, Some(&[4, 1]));
        assert_eq!(shown, vec![1, 4]);
        assert_eq!(l.shown(Sort::Album, None), l.order(Sort::Album).to_vec());
        // Albums → tracks in library order, whatever the order of the keys.
        let keys = [l.albums[4].key, l.albums[0].key];
        assert_eq!(ix.track_ids(&keys), vec![10, 11, 12, 50, 51]);
        assert_eq!(ix.track_ids(&[12345]), Vec::<i64>::new());
        assert!(ix.reader_bytes() > 0 && list_bytes(l) > 0);
    }

    #[test]
    fn sort_names_round_trip() {
        for s in Sort::ALL {
            assert_eq!(Sort::parse(s.key()), Some(s));
        }
        assert_eq!(Sort::parse(" Artist "), Some(Sort::Artist));
        assert_eq!(Sort::parse("date added"), Some(Sort::Added));
        assert_eq!(Sort::parse("rating"), None);
    }
}

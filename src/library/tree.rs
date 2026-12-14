//! The library tree of layout B (README §7.5 "Ağaç (B)"): the four views, nodes
//! grouped from library rows, expansion, search filtering, selection and the
//! visible rows. Pure data; drawing lives in `ui::widgets::tree`.
//!
//! Memory (README §19): a node is a handful of numbers — its parent, the range of
//! its children, its track count and pieces of one shared text (its value as
//! stored, that value folded, its right-hand text) — so the tree of a 150,000-track
//! library takes ~2 MB (`xtask bench-library`: 2.2 MB for 15,733 albums of ~9,600
//! artists) and the database's group rows are not kept.
//! A node's identity ([`Key::Path`]) is put together only when expansion or the
//! selection has to survive a rebuild. The fixed texts ("All Music", "Radio",
//! "Unknown artist", "16 albums"…) are looked up when a row is drawn, in the
//! current language.

use std::cmp::Ordering;
use std::collections::hash_map::Entry as Slot;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crate::i18n::{self, Lang};
use crate::library::query::fold;
use crate::library::track::TrackInfo;
use crate::util::text::{format_thousands, natural_cmp};

/// How the library is grouped (search box context menu and Preferences).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum View {
    /// Album artist (else artist) › album.
    #[default]
    ArtistAlbum,
    GenreArtistAlbum,
    YearAlbum,
    /// Library folders › sub-folders.
    Folder,
}

impl View {
    pub const ALL: [View; 4] = [
        View::ArtistAlbum,
        View::GenreArtistAlbum,
        View::YearAlbum,
        View::Folder,
    ];

    /// The view's name in the current language.
    pub fn label(self) -> &'static str {
        match self {
            View::ArtistAlbum => crate::t!("tree.view_artist_album"),
            View::GenreArtistAlbum => crate::t!("tree.view_genre_artist_album"),
            View::YearAlbum => crate::t!("tree.view_year_album"),
            View::Folder => crate::t!("tree.view_folder"),
        }
    }

    /// Config value (`display.tree_view`).
    pub fn key(self) -> &'static str {
        match self {
            View::ArtistAlbum => "artist_album",
            View::GenreArtistAlbum => "genre_artist_album",
            View::YearAlbum => "year_album",
            View::Folder => "folder",
        }
    }

    pub fn parse(s: &str) -> Option<View> {
        View::ALL.into_iter().find(|v| v.key() == s)
    }

    /// Label of an empty value at grouping level `level` (0 = outermost), in the
    /// current language.
    fn unknown(self, level: usize) -> &'static str {
        match (self, level) {
            (View::ArtistAlbum, 0) | (View::GenreArtistAlbum, 1) => {
                crate::t!("tree.unknown_artist")
            }
            (View::GenreArtistAlbum, 0) => crate::t!("tree.unknown_genre"),
            (View::YearAlbum, 0) => crate::t!("tree.unknown_year"),
            (View::Folder, _) => crate::t!("tree.unknown_folder"),
            _ => crate::t!("tree.unknown_album"),
        }
    }
}

/// One leaf group as the database returns it: an album (album views) or a folder
/// that directly holds tracks (Folder view).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Raw values from the outermost level to the leaf — `[artist, album]`,
    /// `[genre, artist, album]`, `[year, album]`, or for Folder the library folder
    /// followed by the sub-folder names. Empty = unknown.
    pub path: Vec<String>,
    /// Right-hand text of an album leaf: its year (Year › Album: the artist).
    /// Unused in the Folder view, which shows track counts.
    pub detail: String,
    pub tracks: u32,
}

/// Identity of a node across rebuilds (folded values, so case variants merge).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    All,
    Path(Vec<String>),
    Radio,
    Station(String),
    Browse,
}

/// What a node stands for, for sending to a playlist or playing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    /// Every library track.
    All,
    /// A group: the raw values from the outermost level down (see [`Entry::path`]).
    Group(View, Vec<String>),
    Radio,
    /// A favourite radio station (uuid).
    Station(String),
    /// "Browse…" (opens the Radio browser).
    Browse,
}

impl Pick {
    /// Whether track `t` is below this node: the album views compare the
    /// grouping values case-insensitively (empty = unknown), Folder compares
    /// whole path components. The radio branch holds no library tracks.
    pub fn matches(&self, t: &TrackInfo) -> bool {
        match self {
            Pick::All => true,
            Pick::Radio | Pick::Station(_) | Pick::Browse => false,
            Pick::Group(View::Folder, values) => {
                let Some((root, subs)) = values.split_first() else {
                    return false;
                };
                let mut dir = root.trim_end_matches(['\\', '/']).to_string();
                for s in subs {
                    dir.push('\\');
                    dir.push_str(s);
                }
                let path = t.path.replace('/', "\\");
                path.len() > dir.len()
                    && path.as_bytes().get(dir.len()) == Some(&b'\\')
                    && fold(&path[..dir.len()]) == fold(&dir)
            }
            Pick::Group(view, values) => {
                let fields = group_values(*view, t);
                values.len() <= fields.len()
                    && values
                        .iter()
                        .zip(fields.iter())
                        .all(|(v, f)| fold(v.trim()) == fold(f.trim()))
            }
        }
    }
}

/// Leaf entries of `view` computed from tracks in memory (the demo fixture;
/// the window gets them from the database). Folder entries are relative to
/// the deepest of `roots` that holds the track.
pub fn entries_from(view: View, tracks: &[&TrackInfo], roots: &[String]) -> Vec<Entry> {
    // Folded path → (entry, detail candidates).
    let mut groups: HashMap<Vec<String>, Entry> = HashMap::new();
    let mut order: Vec<Vec<String>> = Vec::new();
    for t in tracks {
        let (path, detail) = match view {
            View::Folder => {
                let p = t.path.replace('/', "\\");
                let Some(root) = roots
                    .iter()
                    .filter(|r| {
                        let r = r.trim_end_matches(['\\', '/']);
                        p.len() > r.len()
                            && p.as_bytes().get(r.len()) == Some(&b'\\')
                            && fold(&p[..r.len()]) == fold(r)
                    })
                    .max_by_key(|r| r.len())
                else {
                    continue;
                };
                let r = root.trim_end_matches(['\\', '/']);
                let rest = &p[r.len() + 1..];
                let mut path = vec![root.clone()];
                let dirs: Vec<&str> = rest.split('\\').collect();
                if let Some((_, parents)) = dirs.split_last() {
                    path.extend(parents.iter().map(|d| d.to_string()));
                }
                (path, String::new())
            }
            View::YearAlbum => {
                let mut v = group_values(view, t);
                v.truncate(2);
                let artist = if t.album_artist.trim().is_empty() {
                    t.artist.clone()
                } else {
                    t.album_artist.clone()
                };
                (v, artist)
            }
            _ => {
                let year = crate::library::db::year_of(&t.date)
                    .map(|y| y.to_string())
                    .unwrap_or_default();
                (group_values(view, t), year)
            }
        };
        let key: Vec<String> = path.iter().map(|v| fold(v.trim())).collect();
        match groups.get_mut(&key) {
            Some(e) => {
                e.tracks += 1;
                if e.detail.is_empty() {
                    e.detail = detail;
                }
            }
            None => {
                order.push(key.clone());
                groups.insert(
                    key,
                    Entry {
                        path: path.iter().map(|v| v.trim().to_string()).collect(),
                        detail,
                        tracks: 1,
                    },
                );
            }
        }
    }
    order
        .into_iter()
        .filter_map(|k| groups.remove(&k))
        .collect()
}

/// Grouping values of a track in an album view, outermost first.
fn group_values(view: View, t: &TrackInfo) -> Vec<String> {
    let artist = if t.album_artist.trim().is_empty() {
        t.artist.clone()
    } else {
        t.album_artist.clone()
    };
    let year = || {
        crate::library::db::year_of(&t.date)
            .map(|y| y.to_string())
            .unwrap_or_default()
    };
    match view {
        View::ArtistAlbum => vec![artist, t.album.clone()],
        View::GenreArtistAlbum => vec![t.genre.clone(), artist, t.album.clone()],
        View::YearAlbum => vec![year(), t.album.clone()],
        View::Folder => Vec::new(),
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Arrow {
    None,
    Collapsed,
    Expanded,
}

/// A visible row, for drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row<'a> {
    pub level: usize,
    pub label: &'a str,
    pub detail: &'a str,
    pub arrow: Arrow,
    pub selected: bool,
}

/// A piece of [`Tree::text`]: byte offset and length.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Span {
    start: u32,
    len: u32,
}

/// Appends `s` to `text`; returns where it went.
fn push_text(text: &mut String, s: &str) -> Span {
    let start = text.len() as u32;
    text.push_str(s);
    Span {
        start,
        len: s.len() as u32,
    }
}

fn span_text(text: &str, s: Span) -> &str {
    let start = s.start as usize;
    text.get(start..start + s.len as usize).unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// All Music.
    All,
    /// A grouping value: an artist, an album, a folder…
    Group,
    Radio,
    /// A favourite station: its index in [`Tree::radio`].
    Station(u32),
    /// "Browse…".
    Browse,
}

/// The parent of the top-level nodes (All Music, Radio).
const TOP: u32 = u32::MAX;

#[derive(Clone, Copy, Debug)]
struct Node {
    kind: Kind,
    level: u32,
    parent: u32,
    /// The children: `first..first + count`. Nodes are stored level by level, so a
    /// node's children sit next to each other, after it.
    first: u32,
    count: u32,
    /// Group: the value as stored (its first spelling in sort order).
    raw: Span,
    /// Group: `fold(raw.trim())` — the node's identity below its parent and the text
    /// the filter looks in (an unknown value's label is folded when filtering).
    folded: Span,
    /// Group: the right-hand text (a count, an album's year or artist).
    detail: Span,
    /// Tracks at or below the node.
    tracks: u32,
}

impl Node {
    fn new(kind: Kind, level: u32, parent: u32) -> Node {
        Node {
            kind,
            level,
            parent,
            first: 0,
            count: 0,
            raw: Span::default(),
            folded: Span::default(),
            detail: Span::default(),
            tracks: 0,
        }
    }
}

struct Filter {
    query: String,
    shown: Vec<bool>,
    /// Expanded while filtering: the matches and the way to them, then what the
    /// user opens or closes.
    open: Vec<bool>,
    /// The selection from before the filter; it comes back when the filter ends
    /// and nothing else was picked meanwhile.
    before: Option<Key>,
}

/// The languages All Music's right-hand text is made in.
const LANGS: [Lang; 2] = [Lang::En, Lang::Tr];

/// The tree with its state.
pub struct Tree {
    view: View,
    /// All Music, the groups level by level, then the Radio branch.
    nodes: Vec<Node>,
    /// The texts the nodes' spans point into.
    text: String,
    /// The favourite stations (uuid, name).
    radio: Vec<(String, String)>,
    /// The Radio node; the library nodes are `0..radio_node`.
    radio_node: u32,
    /// All Music's right-hand text ("16 albums") per language.
    root_detail: Vec<(Lang, String)>,
    /// Keys of the nodes expanded outside a filter. Kept across rebuilds: a node
    /// that comes back opens again.
    expanded: HashSet<Key>,
    /// `expanded` per node.
    open: Vec<bool>,
    filter: Option<Filter>,
    /// The visible rows (nodes).
    rows: Vec<u32>,
    selected: Option<u32>,
}

impl Default for Tree {
    fn default() -> Tree {
        Tree::new(View::default(), &[], &[])
    }
}

/// Empty values sort after the others; the rest in natural order.
fn cmp_values(a: &str, b: &str) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        _ => natural_cmp(a, b),
    }
}

/// Appends `folded` with every ASCII digit run written as the number of its
/// significant digits (three digits) followed by them: plain string order of these
/// keys is the order [`natural_cmp`] gives the folded texts, without folding both
/// texts again on every comparison (a 150,000-track library sorts ~16,000 albums).
/// `false` for a run of 1,000 significant digits or more.
fn push_natural_key(folded: &str, out: &mut String) -> bool {
    use std::fmt::Write;
    let mut rest = folded;
    while let Some(start) = rest.find(|c: char| c.is_ascii_digit()) {
        out.push_str(&rest[..start]);
        let run = &rest[start..];
        let len = run.find(|c: char| !c.is_ascii_digit()).unwrap_or(run.len());
        let digits = run[..len].trim_start_matches('0');
        if digits.len() > 999 {
            return false;
        }
        // A digit run against any other character still compares like a digit: the
        // key starts with one too.
        let _ = write!(out, "{:03}{digits}", digits.len());
        rest = &run[len..];
    }
    out.push_str(rest);
    true
}

/// The [`push_natural_key`] of `raw` folded as [`natural_cmp`] folds it: plain
/// string order of these keys is the tree's order of the values (the filter panel
/// sorts its lists with it, Faz 32b). `None` for a digit run too long for a key.
pub(crate) fn natural_sort_key(raw: &str) -> Option<String> {
    let mut out = String::new();
    push_natural_key(&crate::util::text::fold(raw), &mut out).then_some(out)
}

/// The sort keys of every entry's path in one text: per value whether it is empty
/// and the [`push_natural_key`] of the value folded as [`natural_cmp`] folds it.
/// Ordered like [`cmp_values`]: empty last, then natural order, then the raw text
/// (as it breaks ties).
struct SortKeys {
    text: String,
    keys: Vec<(bool, Span)>,
    /// Entry `i`'s keys are `keys[start[i]..start[i + 1]]`.
    start: Vec<u32>,
}

impl SortKeys {
    /// `None` when a value has a digit run too long for a key.
    fn new(entries: &[Entry]) -> Option<SortKeys> {
        let values = entries.iter().map(|e| e.path.len()).sum();
        let mut keys = Vec::with_capacity(values);
        let mut start = Vec::with_capacity(entries.len() + 1);
        let mut text = String::new();
        for e in entries {
            start.push(keys.len() as u32);
            for raw in &e.path {
                let at = text.len();
                if !push_natural_key(&crate::util::text::fold(raw), &mut text) {
                    return None;
                }
                let len = (text.len() - at) as u32;
                keys.push((
                    raw.is_empty(),
                    Span {
                        start: at as u32,
                        len,
                    },
                ));
            }
        }
        start.push(keys.len() as u32);
        Some(SortKeys { text, keys, start })
    }

    fn of(&self, i: usize) -> &[(bool, Span)] {
        let (a, b) = (self.start[i] as usize, self.start[i + 1] as usize);
        &self.keys[a..b]
    }

    fn cmp(&self, entries: &[Entry], a: usize, b: usize) -> Ordering {
        let (ka, kb) = (self.of(a), self.of(b));
        for (level, (x, y)) in ka.iter().zip(kb).enumerate() {
            let o =
                x.0.cmp(&y.0)
                    .then_with(|| span_text(&self.text, x.1).cmp(span_text(&self.text, y.1)))
                    .then_with(|| entries[a].path[level].cmp(&entries[b].path[level]));
            if o.is_ne() {
                return o;
            }
        }
        ka.len().cmp(&kb.len())
    }
}

/// Indices of the `entries` with a path, sorted level by level with [`cmp_values`]
/// (a shorter path first when one is a prefix of the other); stable.
fn sorted_entries(entries: &[Entry]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..entries.len())
        .filter(|&i| !entries[i].path.is_empty())
        .collect();
    match SortKeys::new(entries) {
        Some(keys) => order.sort_by(|&a, &b| keys.cmp(entries, a, b)),
        None => order.sort_by(|&a, &b| {
            let (a, b) = (&entries[a].path, &entries[b].path);
            for (x, y) in a.iter().zip(b) {
                let o = cmp_values(x, y);
                if o.is_ne() {
                    return o;
                }
            }
            a.len().cmp(&b.len())
        }),
    }
    order
}

impl Tree {
    /// A tree of `entries` with the favourite stations `radio` (uuid, name).
    /// All Music starts expanded.
    pub fn new(view: View, entries: &[Entry], radio: &[(String, String)]) -> Tree {
        let mut t = Tree {
            view,
            nodes: Vec::new(),
            text: String::new(),
            radio: Vec::new(),
            radio_node: 0,
            root_detail: Vec::new(),
            expanded: HashSet::from([Key::All]),
            open: Vec::new(),
            filter: None,
            rows: Vec::new(),
            selected: None,
        };
        t.build(entries);
        t.push_radio(radio);
        t.sync_open();
        t.refresh_rows();
        t
    }

    pub fn view(&self) -> View {
        self.view
    }

    /// New library contents (or a new view): expansion and selection are kept
    /// where the nodes still exist; a new view starts collapsed again.
    pub fn set_entries(&mut self, view: View, entries: &[Entry], radio: &[(String, String)]) {
        let selected = self.selected.map(|n| self.key(n));
        if view != self.view {
            self.view = view;
            self.expanded = HashSet::from([Key::All]);
        }
        let filter = self.filter.take().map(|f| (f.query, f.before));
        self.build(entries);
        self.push_radio(radio);
        self.selected = selected.and_then(|k| self.find(&k));
        self.sync_open();
        if let Some((query, before)) = filter {
            self.apply_filter(&query, before);
        }
        self.refresh_rows();
    }

    /// All Music and the groups of `entries`, level by level (the Radio branch
    /// follows). Each value's node is found by its parent and folded value, so case
    /// variants merge and the node shows the first spelling in sort order; children
    /// come in sort order.
    fn build(&mut self, entries: &[Entry]) {
        // The old tree goes first: a rebuild never holds two.
        self.nodes = Vec::new();
        self.text = String::new();
        self.rows = Vec::new();
        self.open = Vec::new();
        let order = sorted_entries(entries);
        let mut nodes = vec![Node::new(Kind::All, 0, TOP)];
        let mut text = String::new();
        // The node each sorted entry has reached (All Music before the first level).
        let mut at: Vec<u32> = vec![0; order.len()];
        let depth = order
            .iter()
            .map(|&e| entries[e].path.len())
            .max()
            .unwrap_or(0);
        // The previous level's nodes.
        let mut parents = 0..1u32;
        for level in 0..depth {
            // The level's nodes in the order their first entries come.
            let mut new: Vec<Node> = Vec::new();
            // Per sorted entry: its node in `new` (`u32::MAX`: the entry ended above).
            let mut slot: Vec<u32> = vec![u32::MAX; order.len()];
            {
                let mut index: HashMap<(u32, String), u32> = HashMap::new();
                // (parent, raw value, node) of the previous entry: the same value
                // under the same parent needs no folding and no lookup.
                let mut last: Option<(u32, &str, u32)> = None;
                for (i, &e) in order.iter().enumerate() {
                    let Some(raw) = entries[e].path.get(level) else {
                        continue;
                    };
                    let parent = at[i];
                    let node = match last {
                        Some((p, r, node)) if p == parent && r == raw.as_str() => node,
                        _ => match index.entry((parent, fold(raw.trim()))) {
                            Slot::Occupied(o) => *o.get(),
                            Slot::Vacant(v) => {
                                let mut n = Node::new(Kind::Group, level as u32 + 1, parent);
                                n.raw = push_text(&mut text, raw);
                                let folded = &v.key().1;
                                n.folded = if folded == raw {
                                    n.raw
                                } else {
                                    push_text(&mut text, folded)
                                };
                                let node = new.len() as u32;
                                new.push(n);
                                *v.insert(node)
                            }
                        },
                    };
                    last = Some((parent, raw.as_str(), node));
                    slot[i] = node;
                }
            }
            // Children next to each other, in the order of their first entries: a
            // stable counting sort by parent.
            let base = nodes.len() as u32;
            let width = (parents.end - parents.start) as usize;
            let mut start = vec![0u32; width + 1];
            for n in &new {
                start[(n.parent - parents.start) as usize + 1] += 1;
            }
            for k in 0..width {
                start[k + 1] += start[k];
            }
            for (k, p) in parents.clone().enumerate() {
                nodes[p as usize].first = base + start[k];
                nodes[p as usize].count = start[k + 1] - start[k];
            }
            let mut placed = vec![0u32; new.len()];
            let mut level_nodes = new.clone();
            for (i, n) in new.iter().enumerate() {
                let k = (n.parent - parents.start) as usize;
                placed[i] = start[k];
                level_nodes[start[k] as usize] = *n;
                start[k] += 1;
            }
            drop(new);
            nodes.extend_from_slice(&level_nodes);
            for (i, &s) in slot.iter().enumerate() {
                if let Some(&p) = placed.get(s as usize) {
                    at[i] = base + p;
                }
            }
            parents = base..nodes.len() as u32;
        }
        // Counts and the leaves' right-hand texts, entry by entry in sort order: a
        // node counts as a leaf (album, folder with tracks) when an entry ends at it
        // before any leaf below it was counted; that first entry gives its detail.
        let mut leaves = vec![0u32; nodes.len()];
        let mut detail_of = vec![u32::MAX; nodes.len()];
        for (i, &e) in order.iter().enumerate() {
            let leaf = at[i] as usize;
            let first = leaves[leaf] == 0;
            if first {
                detail_of[leaf] = e as u32;
            }
            let tracks = entries[e].tracks;
            let mut n = leaf;
            loop {
                if first {
                    leaves[n] += 1;
                }
                let node = &mut nodes[n];
                node.tracks = node.tracks.saturating_add(tracks);
                if node.parent == TOP {
                    break;
                }
                n = node.parent as usize;
            }
        }
        // Right-hand texts: counts for groups (Folder: tracks everywhere), the year
        // (Year › Album: the artist) for albums. Equal texts are stored once.
        let folder = self.view == View::Folder;
        let mut counts: HashMap<u32, Span> = HashMap::new();
        let mut details: HashMap<&str, Span> = HashMap::new();
        for n in 1..nodes.len() {
            let span = if folder || nodes[n].count > 0 {
                let v = if folder { nodes[n].tracks } else { leaves[n] };
                *counts
                    .entry(v)
                    .or_insert_with(|| push_text(&mut text, &format_thousands(u64::from(v))))
            } else {
                match entries.get(detail_of[n] as usize) {
                    Some(e) if !e.detail.is_empty() => *details
                        .entry(e.detail.as_str())
                        .or_insert_with(|| push_text(&mut text, &e.detail)),
                    _ => Span::default(),
                }
            };
            nodes[n].detail = span;
        }
        let (base, count) = if folder {
            ("common.tracks", nodes[0].tracks)
        } else {
            ("tree.albums", leaves[0])
        };
        let n = format_thousands(u64::from(count));
        self.root_detail = LANGS
            .iter()
            .map(|&lang| {
                let form = i18n::plural_in(lang, base, u64::from(count));
                (lang, i18n::format(form, &[("n", &n)]))
            })
            .collect();
        text.shrink_to_fit();
        self.nodes = nodes;
        self.text = text;
    }

    /// Appends the Radio branch (README §14.3: favourites, then Browse…).
    fn push_radio(&mut self, radio: &[(String, String)]) {
        let r = self.nodes.len() as u32;
        self.radio_node = r;
        self.radio = radio.to_vec();
        let mut node = Node::new(Kind::Radio, 0, TOP);
        node.first = r + 1;
        node.count = radio.len() as u32 + 1;
        self.nodes.push(node);
        for i in 0..radio.len() {
            self.nodes.push(Node::new(Kind::Station(i as u32), 1, r));
        }
        self.nodes.push(Node::new(Kind::Browse, 1, r));
        self.nodes.shrink_to_fit();
    }

    /// New favourite stations (uuid, name): only the Radio branch is rebuilt;
    /// expansion, selection and a running filter are kept.
    pub fn set_radio(&mut self, radio: &[(String, String)]) {
        let selected = self.selected.map(|n| self.key(n));
        self.nodes.truncate(self.radio_node as usize);
        self.push_radio(radio);
        self.selected = selected.and_then(|k| self.find(&k));
        self.sync_open();
        if let Some(f) = self.filter.take() {
            self.apply_filter(&f.query, f.before);
        }
        self.refresh_rows();
    }

    fn text(&self, s: Span) -> &str {
        span_text(&self.text, s)
    }

    fn children(&self, n: u32) -> Range<u32> {
        let node = &self.nodes[n as usize];
        node.first..node.first + node.count
    }

    /// The uuid of a favourite station node.
    fn uuid(&self, station: u32) -> &str {
        self.radio
            .get(station as usize)
            .map_or("", |(uuid, _)| uuid.as_str())
    }

    /// The node's identity (folded values from the top for groups).
    fn key(&self, n: u32) -> Key {
        match self.nodes[n as usize].kind {
            Kind::All => Key::All,
            Kind::Radio => Key::Radio,
            Kind::Browse => Key::Browse,
            Kind::Station(i) => match self.uuid(i) {
                "" => Key::Browse,
                uuid => Key::Station(uuid.to_string()),
            },
            Kind::Group => {
                let mut path = Vec::with_capacity(self.nodes[n as usize].level as usize);
                let mut up = n;
                while up != 0 && up != TOP {
                    let node = &self.nodes[up as usize];
                    path.push(self.text(node.folded).to_string());
                    up = node.parent;
                }
                path.reverse();
                Key::Path(path)
            }
        }
    }

    /// The child of `n` whose folded value is `folded`.
    fn child(&self, n: u32, folded: &str) -> Option<u32> {
        self.children(n)
            .find(|&c| self.text(self.nodes[c as usize].folded) == folded)
    }

    fn find(&self, key: &Key) -> Option<u32> {
        match key {
            Key::All => Some(0),
            Key::Path(path) => {
                let (first, rest) = path.split_first()?;
                let mut n = self.child(0, first)?;
                for folded in rest {
                    n = self.child(n, folded)?;
                }
                Some(n)
            }
            _ => (self.radio_node..self.nodes.len() as u32).find(|&n| self.key(n) == *key),
        }
    }

    /// Recomputes `open` from `expanded` (after the nodes changed).
    fn sync_open(&mut self) {
        let mut open = vec![false; self.nodes.len()];
        for key in &self.expanded {
            if let Some(n) = self.find(key) {
                open[n as usize] = true;
            }
        }
        self.open = open;
    }

    fn is_expanded(&self, n: u32) -> bool {
        match &self.filter {
            Some(f) => f.open[n as usize],
            None => self.open[n as usize],
        }
    }

    fn is_shown(&self, n: u32) -> bool {
        self.filter.as_ref().is_none_or(|f| f.shown[n as usize])
    }

    /// Opens or closes node `n` (the filter's state while filtering).
    fn set_open(&mut self, n: u32, open: bool) {
        if let Some(f) = &mut self.filter {
            f.open[n as usize] = open;
            return;
        }
        let key = self.key(n);
        if open {
            self.expanded.insert(key);
        } else {
            self.expanded.remove(&key);
        }
        self.open[n as usize] = open;
    }

    fn refresh_rows(&mut self) {
        let mut rows = Vec::with_capacity(self.rows.len());
        let mut stack: Vec<u32> = vec![self.radio_node, 0];
        while let Some(n) = stack.pop() {
            if !self.is_shown(n) {
                continue;
            }
            rows.push(n);
            if self.is_expanded(n) {
                stack.extend(self.children(n).rev());
            }
        }
        self.rows = rows;
    }

    /// Search box text: shows matching nodes (case-insensitive, Turkish İ/ı fold)
    /// with everything below a match and the way to it; matches come expanded.
    /// The Radio branch is hidden while filtering. Empty text ends the filter.
    pub fn set_filter(&mut self, text: &str) {
        let q = fold(text.trim());
        if self.filter.as_ref().map(|f| f.query.as_str()) == Some(q.as_str())
            || (q.is_empty() && self.filter.is_none())
        {
            return;
        }
        if q.is_empty() {
            let before = self.filter.take().and_then(|f| f.before);
            match self.selected {
                // A node picked while filtering stays selected: its way opens.
                Some(s) => {
                    let mut up = self.nodes[s as usize].parent;
                    while up != TOP {
                        self.set_open(up, true);
                        up = self.nodes[up as usize].parent;
                    }
                }
                None => self.selected = before.and_then(|k| self.find(&k)),
            }
        } else {
            let before = match &self.filter {
                Some(f) => f.before.clone(),
                None => self.selected.map(|n| self.key(n)),
            };
            self.apply_filter(&q, before);
            if let Some(s) = self.selected {
                if !self.is_shown(s) || !self.ancestors_expanded(s) {
                    self.selected = None;
                }
            }
        }
        self.refresh_rows();
    }

    fn apply_filter(&mut self, q: &str, before: Option<Key>) {
        let library = self.radio_node as usize;
        // Folded labels of unknown values per level, in the current language.
        let mut unknown: Vec<String> = Vec::new();
        let mut matched = vec![false; library];
        for (n, m) in matched.iter_mut().enumerate().skip(1) {
            let node = &self.nodes[n];
            *m = if self.text(node.raw).trim().is_empty() {
                let level = node.level as usize;
                while unknown.len() < level {
                    unknown.push(fold(self.view.unknown(unknown.len())));
                }
                unknown[level - 1].contains(q)
            } else {
                self.text(node.folded).contains(q)
            };
        }
        // Below a match (parents come before their children)…
        let mut under = vec![false; library];
        for n in 1..library {
            let p = self.nodes[n].parent as usize;
            under[n] = under[p] || matched[p];
        }
        // …and a match at or below (children after their parents).
        let mut any = matched;
        for n in (1..library).rev() {
            if any[n] {
                any[self.nodes[n].parent as usize] = true;
            }
        }
        let mut shown = vec![false; self.nodes.len()];
        let mut open = vec![false; self.nodes.len()];
        for n in 0..library {
            shown[n] = any[n] || under[n];
            // Matches and the way to them come expanded.
            open[n] = any[n] && self.nodes[n].count > 0;
        }
        self.filter = Some(Filter {
            query: q.to_string(),
            shown,
            open,
            before,
        });
    }

    pub fn filtering(&self) -> bool {
        self.filter.is_some()
    }

    /// The filter found nothing ("No matches").
    pub fn no_matches(&self) -> bool {
        self.filter.is_some() && self.rows.is_empty()
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// The node's label in the current language.
    fn label(&self, n: u32) -> &str {
        let node = &self.nodes[n as usize];
        match node.kind {
            Kind::All => crate::t!("tree.all_music"),
            Kind::Radio => crate::t!("tree.radio"),
            Kind::Browse => crate::t!("tree.browse"),
            Kind::Station(i) => self
                .radio
                .get(i as usize)
                .map_or("", |(_, name)| name.as_str()),
            Kind::Group => {
                let raw = self.text(node.raw);
                if raw.trim().is_empty() {
                    self.view.unknown(node.level as usize - 1)
                } else {
                    raw
                }
            }
        }
    }

    /// The node's right-hand text.
    fn detail(&self, n: u32) -> &str {
        let node = &self.nodes[n as usize];
        match node.kind {
            Kind::All => {
                let lang = i18n::lang();
                self.root_detail
                    .iter()
                    .find(|(l, _)| *l == lang)
                    .or(self.root_detail.first())
                    .map_or("", |(_, s)| s.as_str())
            }
            Kind::Group => self.text(node.detail),
            Kind::Radio | Kind::Station(_) | Kind::Browse => "",
        }
    }

    pub fn row(&self, i: usize) -> Option<Row<'_>> {
        let &n = self.rows.get(i)?;
        let visible_children = self.children(n).any(|c| self.is_shown(c));
        let arrow = if !visible_children {
            Arrow::None
        } else if self.is_expanded(n) {
            Arrow::Expanded
        } else {
            Arrow::Collapsed
        };
        Some(Row {
            level: self.nodes[n as usize].level as usize,
            label: self.label(n),
            detail: self.detail(n),
            arrow,
            selected: self.selected == Some(n),
        })
    }

    pub fn selected_row(&self) -> Option<usize> {
        let s = self.selected?;
        self.rows.iter().position(|&n| n == s)
    }

    pub fn select_row(&mut self, i: usize) -> bool {
        let Some(&n) = self.rows.get(i) else {
            return false;
        };
        self.selected.replace(n) != Some(n)
    }

    fn ancestors_expanded(&self, n: u32) -> bool {
        let mut up = self.nodes[n as usize].parent;
        while up != TOP {
            if !self.is_expanded(up) {
                return false;
            }
            up = self.nodes[up as usize].parent;
        }
        true
    }

    /// Opens or closes the node of row `i`; a selection inside a closed node
    /// moves to it.
    pub fn toggle_row(&mut self, i: usize) -> bool {
        let Some(&n) = self.rows.get(i) else {
            return false;
        };
        if self.nodes[n as usize].count == 0 {
            return false;
        }
        self.set_open(n, !self.is_expanded(n));
        if let Some(s) = self.selected {
            if !self.ancestors_expanded(s) {
                self.selected = Some(n);
            }
        }
        self.refresh_rows();
        true
    }

    fn set_expanded(&mut self, n: u32, open: bool) -> bool {
        if self.nodes[n as usize].count == 0 || self.is_expanded(n) == open {
            return false;
        }
        self.set_open(n, open);
        self.refresh_rows();
        true
    }

    /// Expands the nodes along `path` (raw values) and selects the last one —
    /// for restoring state and for the demo fixture.
    pub fn reveal(&mut self, path: &[&str], select: bool) -> bool {
        let mut node = 0;
        for v in path {
            match self.child(node, &fold(v.trim())) {
                Some(n) => node = n,
                None => return false,
            }
        }
        let mut up = self.nodes[node as usize].parent;
        while up != TOP {
            self.set_open(up, true);
            up = self.nodes[up as usize].parent;
        }
        if select {
            self.selected = Some(node);
        } else {
            self.set_open(node, true);
        }
        self.refresh_rows();
        true
    }

    /// Keyboard navigation (rows); returns whether the selection changed.
    pub fn key_nav(&mut self, nav: Nav, page_rows: usize) -> bool {
        let count = self.rows.len();
        if count == 0 {
            return false;
        }
        let cur = self.selected_row();
        let target = match (nav, cur) {
            (_, None) => 0,
            (Nav::Up, Some(r)) => r.saturating_sub(1),
            (Nav::Down, Some(r)) => (r + 1).min(count - 1),
            (Nav::PageUp, Some(r)) => r.saturating_sub(page_rows.max(1)),
            (Nav::PageDown, Some(r)) => (r + page_rows.max(1)).min(count - 1),
            (Nav::Home, Some(_)) => 0,
            (Nav::End, Some(_)) => count - 1,
            (Nav::Left, Some(r)) => {
                let n = self.rows[r];
                if self.set_expanded(n, false) {
                    return false;
                }
                match self.nodes[n as usize].parent {
                    TOP => r,
                    p => self.rows.iter().position(|&x| x == p).unwrap_or(r),
                }
            }
            (Nav::Right, Some(r)) => {
                let n = self.rows[r];
                if self.set_expanded(n, true) {
                    return false;
                }
                if self.is_expanded(n)
                    && r + 1 < count
                    && self.nodes[self.rows[r + 1] as usize].parent == n
                {
                    r + 1
                } else {
                    r
                }
            }
        };
        self.select_row(target)
    }

    /// What the selected node stands for.
    pub fn selected_pick(&self) -> Option<Pick> {
        self.pick(self.selected?)
    }

    /// What row `i` stands for.
    pub fn row_pick(&self, i: usize) -> Option<Pick> {
        self.pick(*self.rows.get(i)?)
    }

    pub fn row_is_leaf(&self, i: usize) -> bool {
        self.rows
            .get(i)
            .is_some_and(|&n| self.nodes[n as usize].count == 0)
    }

    fn pick(&self, n: u32) -> Option<Pick> {
        let node = self.nodes.get(n as usize)?;
        Some(match node.kind {
            Kind::All => Pick::All,
            Kind::Radio => Pick::Radio,
            Kind::Browse => Pick::Browse,
            Kind::Station(i) => match self.uuid(i) {
                "" => Pick::Browse,
                uuid => Pick::Station(uuid.to_string()),
            },
            Kind::Group => {
                let mut values = Vec::with_capacity(node.level as usize);
                let mut up = n;
                while up != 0 && up != TOP {
                    let node = &self.nodes[up as usize];
                    values.push(self.text(node.raw).to_string());
                    up = node.parent;
                }
                values.reverse();
                Pick::Group(self.view, values)
            }
        })
    }

    /// Label of the selected node ("All Music", an artist, an album…).
    pub fn selected_label(&self) -> Option<&str> {
        self.selected.map(|n| self.label(n))
    }

    /// Tracks below the selected node (0 for the Radio branch).
    pub fn selected_tracks(&self) -> u32 {
        self.selected
            .map(|n| &self.nodes[n as usize])
            .filter(|node| matches!(node.kind, Kind::All | Kind::Group))
            .map_or(0, |node| node.tracks)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Nav {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    /// Close, else go to the parent.
    Left,
    /// Open, else go to the first child.
    Right,
}

/// The tree before Faz 17 (one heap node per value, keys on every node), kept as
/// the reference the equivalence tests compare with.
#[cfg(test)]
#[path = "tree_reference.rs"]
mod reference;

#[cfg(test)]
mod tests {
    use super::*;

    fn album(artist: &str, album: &str, year: &str, tracks: u32) -> Entry {
        Entry {
            path: vec![artist.into(), album.into()],
            detail: year.into(),
            tracks,
        }
    }

    /// README Ek A: 9 artists, 16 albums.
    pub(crate) fn demo() -> Vec<Entry> {
        vec![
            album("Northern Static", "Low Tide Radio", "2019", 10),
            album("Mara Velden", "Glass Orchard", "2021", 9),
            album("The Quiet Engines", "Signal Path", "2016", 11),
            album("Ilse Corva", "Paper Satellites", "2023", 8),
            album("Halvard Trio", "Winter Sessions", "2014", 8),
            album("Aster Lane", "Porch Light", "2017", 9),
            album("Aster Lane", "Small Hours", "2020", 10),
            album("Halvard Trio", "Live at Nordlys", "2017", 7),
            album("Ilse Corva", "Telemetry EP", "2020", 4),
            album("Kestrel & Vane", "Field Recordings", "2018", 12),
            album("Mara Velden", "Undergrowth", "2018", 10),
            album("Northern Static", "Coastline Demos", "2016", 6),
            album("Odd Meridian", "Quiet Machines", "2022", 9),
            album("Sela Moor", "North Facing", "2019", 10),
            album("Sela Moor", "Tidewater", "2015", 11),
            album("The Quiet Engines", "Cold Start", "2012", 9),
        ]
    }

    fn labels(t: &Tree) -> Vec<String> {
        (0..t.row_count())
            .map(|i| {
                let r = t.row(i).unwrap();
                format!("{}{}", "  ".repeat(r.level), r.label)
            })
            .collect()
    }

    fn natural_key(folded: &str) -> Option<String> {
        let mut out = String::new();
        push_natural_key(folded, &mut out).then_some(out)
    }

    /// The sort key of one grouping value, as [`SortKeys`] orders it.
    fn value_key(raw: &str) -> Option<(bool, String, &str)> {
        let folded = crate::util::text::fold(raw);
        Some((raw.is_empty(), natural_key(&folded)?, raw))
    }

    #[test]
    fn natural_keys_sort_like_natural_cmp() {
        let values = [
            "",
            "0",
            "00",
            "007",
            "7",
            "07",
            "10",
            "9",
            "a",
            "A",
            "a1",
            "a01",
            "a1b",
            "a01c",
            "a 1",
            "a-1",
            "a:1",
            "a/1",
            "a10",
            "a9",
            "a9b",
            "Ä",
            "ä1",
            "İstanbul",
            "ıstanbul",
            "Istanbul",
            "ß",
            "ss",
            "Track 2",
            "Track 10",
            "track 02",
            "1999",
            "2001",
            "x\u{1F600}",
            "12345678901234567890123",
            "12345678901234567890124",
            "9 b",
            "10 a",
        ];
        for a in values {
            for b in values {
                let by_key = value_key(a).cmp(&value_key(b));
                assert_eq!(by_key, cmp_values(a, b), "{a:?} vs {b:?}");
            }
        }
        assert_eq!(
            natural_key("cd 1 track 007").as_deref(),
            Some("cd 0011 track 0017")
        );
        assert_eq!(natural_key(&"9".repeat(1000)), None);
        // The entry order uses the same keys, level by level.
        let entries: Vec<Entry> = values.iter().map(|v| album(v, v, "", 1)).collect();
        let order = sorted_entries(&entries);
        for w in order.windows(2) {
            let (a, b) = (values[w[0]], values[w[1]]);
            assert_ne!(cmp_values(a, b), Ordering::Greater, "{a:?} before {b:?}");
        }
    }

    #[test]
    fn long_digit_runs_fall_back_to_the_comparator() {
        let long = "1".repeat(1200);
        let entries = vec![album(&long, "B", "", 1), album("2", "A", "", 1)];
        let t = Tree::new(View::ArtistAlbum, &entries, &[]);
        assert_eq!(t.row(1).map(|r| r.label), Some("2"));
        assert_eq!(t.row(2).map(|r| r.label), Some(long.as_str()));
    }

    #[test]
    fn artist_album_view() {
        let t = Tree::new(View::ArtistAlbum, &demo(), &[]);
        assert_eq!(
            labels(&t),
            [
                "All Music",
                "  Aster Lane",
                "  Halvard Trio",
                "  Ilse Corva",
                "  Kestrel & Vane",
                "  Mara Velden",
                "  Northern Static",
                "  Odd Meridian",
                "  Sela Moor",
                "  The Quiet Engines",
                "Radio",
            ]
        );
        let root = t.row(0).unwrap();
        assert_eq!((root.detail, root.arrow), ("16 albums", Arrow::Expanded));
        let aster = t.row(1).unwrap();
        assert_eq!((aster.detail, aster.arrow), ("2", Arrow::Collapsed));
        assert_eq!(t.row(4).unwrap().detail, "1");
        assert_eq!(
            t.row(10).unwrap().arrow,
            Arrow::Collapsed,
            "Radio has Browse…"
        );
    }

    #[test]
    fn demo_state_and_selection() {
        let mut t = Tree::new(View::ArtistAlbum, &demo(), &[]);
        assert!(t.reveal(&["Northern Static"], false));
        assert!(t.reveal(&["Mara Velden"], false));
        assert!(t.reveal(&["Northern Static", "Low Tide Radio"], true));
        let l = labels(&t);
        assert_eq!(
            l[5..10],
            [
                "  Mara Velden",
                "    Glass Orchard",
                "    Undergrowth",
                "  Northern Static",
                "    Coastline Demos"
            ]
        );
        assert_eq!(l[10], "    Low Tide Radio");
        assert_eq!(t.selected_row(), Some(10));
        let r = t.row(10).unwrap();
        assert_eq!((r.detail, r.arrow, r.selected), ("2019", Arrow::None, true));
        assert_eq!(
            t.selected_pick(),
            Some(Pick::Group(
                View::ArtistAlbum,
                vec!["Northern Static".into(), "Low Tide Radio".into()]
            ))
        );
        assert_eq!(t.selected_tracks(), 10);
        // Closing the artist moves the selection to it.
        assert!(t.toggle_row(8));
        assert_eq!(t.selected_row(), Some(8));
        assert_eq!(
            t.selected_pick(),
            Some(Pick::Group(
                View::ArtistAlbum,
                vec!["Northern Static".into()]
            ))
        );
        assert_eq!(t.row_pick(0), Some(Pick::All));
        assert!(!t.toggle_row(6), "a leaf does not toggle");
    }

    #[test]
    fn filter_shows_matches_expanded() {
        let mut t = Tree::new(View::ArtistAlbum, &demo(), &[]);
        // Artist matches: all of its albums.
        t.set_filter("static");
        assert_eq!(
            labels(&t),
            [
                "All Music",
                "  Northern Static",
                "    Coastline Demos",
                "    Low Tide Radio"
            ]
        );
        // Album matches: only the matching albums under their artists.
        t.set_filter("ORCHARD");
        assert_eq!(
            labels(&t),
            ["All Music", "  Mara Velden", "    Glass Orchard"]
        );
        t.set_filter("quiet");
        assert_eq!(
            labels(&t),
            [
                "All Music",
                "  Odd Meridian",
                "    Quiet Machines",
                "  The Quiet Engines",
                "    Cold Start",
                "    Signal Path",
            ]
        );
        // The user can still close a node while filtering.
        assert!(t.toggle_row(3));
        assert_eq!(t.row_count(), 4);
        t.set_filter("zzz");
        assert!(t.no_matches());
        assert_eq!(t.row_count(), 0);
        // Clearing restores the normal tree (artists closed, Radio back).
        t.set_filter("  ");
        assert!(!t.filtering());
        assert_eq!(t.row_count(), 11);
    }

    #[test]
    fn filter_keeps_or_restores_the_selection() {
        let mut t = Tree::new(View::ArtistAlbum, &demo(), &[]);
        assert!(t.reveal(&["Northern Static"], false));
        assert!(t.reveal(&["Northern Static", "Low Tide Radio"], true));
        assert_eq!(t.selected_label(), Some("Low Tide Radio"));
        // Hidden by the filter: no selection while filtering...
        t.set_filter("zzz");
        assert_eq!(t.selected_label(), None);
        t.set_filter("zz");
        // ...and it comes back when the filter ends.
        t.set_filter("");
        assert_eq!(t.selected_label(), Some("Low Tide Radio"));
        assert_eq!(t.selected_row(), Some(8));
        // A node picked while filtering stays selected; its way opens.
        t.set_filter("glass");
        assert!(t.select_row(2));
        assert_eq!(t.selected_label(), Some("Glass Orchard"));
        t.set_filter("");
        assert_eq!(t.selected_label(), Some("Glass Orchard"));
        assert_eq!(t.row(t.selected_row().unwrap()).unwrap().level, 2);
        // The stash survives a rebuild of the entries.
        t.set_filter("zzz");
        t.set_entries(View::ArtistAlbum, &demo(), &[]);
        t.set_filter("");
        assert_eq!(t.selected_label(), Some("Glass Orchard"));
    }

    #[test]
    fn filter_folds_turkish_letters() {
        let entries = vec![
            album("İlkay Şahin", "Kıyı", "2018", 9),
            album("Ömer Işık", "Istanbul", "2020", 8),
        ];
        let mut t = Tree::new(View::ArtistAlbum, &entries, &[]);
        t.set_filter("ilkay");
        assert_eq!(labels(&t), ["All Music", "  İlkay Şahin", "    Kıyı"]);
        t.set_filter("KIYI");
        assert_eq!(labels(&t), ["All Music", "  İlkay Şahin", "    Kıyı"]);
        t.set_filter("ışı");
        assert_eq!(labels(&t)[1], "  Ömer Işık");
    }

    #[test]
    fn rebuild_keeps_state_and_new_view_resets() {
        let mut t = Tree::new(View::ArtistAlbum, &demo(), &[]);
        t.reveal(&["Sela Moor", "Tidewater"], true);
        let mut more = demo();
        more.push(album("Sela Moor", "Driftwood", "2024", 7));
        t.set_entries(View::ArtistAlbum, &more, &[]);
        assert_eq!(t.row(0).unwrap().detail, "17 albums");
        let l = labels(&t);
        assert_eq!(
            l[9..12],
            ["    Driftwood", "    North Facing", "    Tidewater"]
        );
        assert_eq!(t.selected_row(), Some(11));
        // The selected album disappears: no selection.
        let fewer: Vec<Entry> = more
            .into_iter()
            .filter(|e| e.path[1] != "Tidewater")
            .collect();
        t.set_entries(View::ArtistAlbum, &fewer, &[]);
        assert_eq!(t.selected_row(), None);
        // Case variants merge; empty values are last and labelled.
        let entries = vec![
            album("", "Loose Tracks", "", 3),
            album("aster lane", "Porch Light", "2017", 9),
            album("Aster Lane", "Small Hours", "2020", 10),
        ];
        t.set_entries(View::ArtistAlbum, &entries, &[]);
        assert_eq!(t.row_count(), 4);
        assert_eq!(
            t.row(1).unwrap().label,
            "Aster Lane",
            "first variant in sort order"
        );
        assert_eq!(t.row(1).unwrap().detail, "2");
        assert_eq!(t.row(2).unwrap().label, "Unknown artist");
        assert_eq!(
            t.row_pick(2),
            Some(Pick::Group(View::ArtistAlbum, vec![String::new()]))
        );
    }

    #[test]
    fn keyboard_navigation() {
        let mut t = Tree::new(View::ArtistAlbum, &demo(), &[]);
        assert!(t.key_nav(Nav::Down, 10), "first key selects the first row");
        assert_eq!(t.selected_row(), Some(0));
        assert!(t.key_nav(Nav::Down, 10));
        assert_eq!(t.selected_row(), Some(1));
        // Right opens, Right again goes to the first child, Left goes back up,
        // Left again closes.
        assert!(!t.key_nav(Nav::Right, 10));
        assert_eq!(t.row(1).unwrap().arrow, Arrow::Expanded);
        assert!(t.key_nav(Nav::Right, 10));
        assert_eq!(
            t.row(t.selected_row().unwrap()).unwrap().label,
            "Porch Light"
        );
        assert!(t.key_nav(Nav::Left, 10));
        assert_eq!(t.selected_row(), Some(1));
        assert!(!t.key_nav(Nav::Left, 10));
        assert_eq!(t.row(1).unwrap().arrow, Arrow::Collapsed);
        assert!(t.key_nav(Nav::End, 10));
        assert_eq!(t.row(t.selected_row().unwrap()).unwrap().label, "Radio");
        assert!(t.key_nav(Nav::PageUp, 4));
        assert_eq!(t.selected_row(), Some(6));
        assert!(t.key_nav(Nav::Home, 4));
        assert_eq!(t.selected_row(), Some(0));
        assert!(!t.key_nav(Nav::Up, 4));
    }

    #[test]
    fn genre_year_and_folder_views() {
        let g = |genre: &str, artist: &str, album: &str, year: &str| Entry {
            path: vec![genre.into(), artist.into(), album.into()],
            detail: year.into(),
            tracks: 5,
        };
        let entries = vec![
            g("Jazz", "Halvard Trio", "Winter Sessions", "2014"),
            g("Jazz", "Halvard Trio", "Live at Nordlys", "2017"),
            g("jazz", "Sela Moor", "Tidewater", "2015"),
            g("Dream Pop", "Mara Velden", "Glass Orchard", "2021"),
        ];
        let mut t = Tree::new(View::GenreArtistAlbum, &entries, &[]);
        assert_eq!(labels(&t), ["All Music", "  Dream Pop", "  Jazz", "Radio"]);
        assert_eq!(t.row(2).unwrap().detail, "3");
        t.reveal(&["Jazz", "Halvard Trio"], false);
        assert_eq!(t.row(3).unwrap().label, "Halvard Trio");
        assert_eq!(t.row(3).unwrap().detail, "2");
        assert_eq!(t.row(4).unwrap().detail, "2017");
        assert_eq!(t.row(4).unwrap().label, "Live at Nordlys");

        let y = |year: &str, album: &str, artist: &str| Entry {
            path: vec![year.into(), album.into()],
            detail: artist.into(),
            tracks: 9,
        };
        let entries = vec![
            y("2019", "Low Tide Radio", "Northern Static"),
            y("2019", "North Facing", "Sela Moor"),
            y("2016", "Signal Path", "The Quiet Engines"),
            y("", "Loose", ""),
        ];
        let mut t = Tree::new(View::YearAlbum, &entries, &[]);
        assert_eq!(
            labels(&t),
            ["All Music", "  2016", "  2019", "  Unknown year", "Radio"]
        );
        t.reveal(&["2019"], false);
        assert_eq!(t.row(3).unwrap().detail, "Northern Static");

        let f = |parts: &[&str], tracks: u32| Entry {
            path: parts.iter().map(|s| s.to_string()).collect(),
            detail: String::new(),
            tracks,
        };
        let entries = vec![
            f(&["C:\\Music", "Northern Static", "Low Tide Radio"], 10),
            f(&["C:\\Music", "Northern Static"], 2),
            f(&["C:\\Music", "Mara Velden", "Glass Orchard"], 9),
            f(&["D:\\Archive"], 4),
        ];
        let mut t = Tree::new(View::Folder, &entries, &[]);
        assert_eq!(t.row(0).unwrap().detail, "25 tracks");
        assert_eq!(
            labels(&t),
            ["All Music", "  C:\\Music", "  D:\\Archive", "Radio"]
        );
        assert_eq!(t.row(1).unwrap().detail, "21");
        t.reveal(&["C:\\Music", "Northern Static"], true);
        assert_eq!(t.selected_tracks(), 12);
        assert_eq!(t.row(t.selected_row().unwrap()).unwrap().detail, "12");
        assert_eq!(
            t.selected_pick(),
            Some(Pick::Group(
                View::Folder,
                vec!["C:\\Music".into(), "Northern Static".into()]
            ))
        );
    }

    #[test]
    fn radio_branch() {
        let radio = vec![("uuid-1".to_string(), "Harbour FM".to_string())];
        let mut t = Tree::new(View::ArtistAlbum, &demo(), &radio);
        let last = t.row_count() - 1;
        assert!(t.toggle_row(last));
        assert_eq!(t.row(last + 1).unwrap().label, "Harbour FM");
        assert_eq!(t.row(last + 2).unwrap().label, "Browse\u{2026}");
        assert_eq!(t.row_pick(last + 1), Some(Pick::Station("uuid-1".into())));
        assert_eq!(t.row_pick(last + 2), Some(Pick::Browse));
        assert!(t.row_is_leaf(last + 2));
        // Hidden while filtering, even when a station matches.
        t.set_filter("harbour");
        assert!(t.no_matches());
        assert_eq!(View::parse("year_album"), Some(View::YearAlbum));
        assert_eq!(
            View::parse("genre_artist_album"),
            Some(View::GenreArtistAlbum)
        );
        assert_eq!(View::parse("x"), None);
        assert_eq!(View::Folder.label(), "Folder");
    }

    #[test]
    fn texts_come_from_the_language_files() {
        // Looked up through plural_in, so the key scan does not see them.
        for lang in LANGS {
            for base in ["tree.albums", "common.tracks"] {
                for n in [1, 2] {
                    assert_ne!(i18n::plural_in(lang, base, n), base, "{base} {lang:?}");
                }
            }
        }
        // All Music's count is made in every language when the tree is built;
        // the labels are looked up when drawn.
        let t = Tree::new(View::ArtistAlbum, &demo(), &[]);
        let tr = |l: Lang| t.root_detail.iter().find(|(x, _)| *x == l).cloned();
        assert_eq!(tr(Lang::En).map(|d| d.1).as_deref(), Some("16 albums"));
        assert_eq!(tr(Lang::Tr).map(|d| d.1).as_deref(), Some("16 albüm"));
        assert_eq!(i18n::text_in(Lang::Tr, "tree.all_music"), "Tüm müzikler");
        // View names: English as before (Preferences › Display compares with it),
        // Turkish as Preferences shows them.
        let names = |lang| {
            [
                "tree.view_artist_album",
                "tree.view_genre_artist_album",
                "tree.view_year_album",
                "tree.view_folder",
            ]
            .map(|k| i18n::text_in(lang, k))
        };
        let english: Vec<&str> = View::ALL.iter().map(|v| v.label()).collect();
        assert_eq!(english, names(Lang::En));
        assert_eq!(
            english,
            [
                "Artist › Album",
                "Genre › Artist › Album",
                "Year › Album",
                "Folder"
            ]
        );
        assert_eq!(
            names(Lang::Tr),
            [
                "Sanatçı › Albüm",
                "Tür › Sanatçı › Albüm",
                "Yıl › Albüm",
                "Klasör yapısı"
            ]
        );
        let one = Tree::new(View::Folder, &[album("C:\\Music", "A", "", 1)][..1], &[]);
        assert_eq!(one.row(0).map(|r| r.detail), Some("1 track"));
        let big = vec![Entry {
            path: vec!["C:\\Music".into()],
            detail: String::new(),
            tracks: 15_733,
        }];
        let t = Tree::new(View::Folder, &big, &[]);
        assert_eq!(t.row(0).map(|r| r.detail), Some("15,733 tracks"));
        assert_eq!(t.row(1).map(|r| r.detail), Some("15,733"));
    }

    #[test]
    fn nodes_are_compact_and_the_rows_lazy() {
        // 2,000 albums of 400 artists: one node per value, children next to each
        // other, the texts in one string.
        let entries: Vec<Entry> = (0..2000)
            .map(|i| {
                album(
                    &format!("Artist {}", i % 400),
                    &format!("Album {i}"),
                    "2001",
                    3,
                )
            })
            .collect();
        let t = Tree::new(View::ArtistAlbum, &entries, &[]);
        assert_eq!(t.radio_node, 1 + 400 + 2000);
        assert_eq!(t.nodes.len(), 2401 + 2);
        assert_eq!(t.row_count(), 1 + 400 + 1, "artists closed");
        assert_eq!(t.nodes[0].count, 400);
        for n in 1..t.radio_node {
            let node = t.nodes[n as usize];
            let p = &t.nodes[node.parent as usize];
            assert!(p.first <= n && n < p.first + p.count, "node {n}");
        }
        // Only the expanded keys are kept as keys.
        assert_eq!(t.expanded.len(), 1);
        assert!(std::mem::size_of::<Node>() <= 56);
        assert_eq!(t.row(0).map(|r| r.detail), Some("2,000 albums"));
    }

    // -- Equivalence with the tree before Faz 17 -------------------------------

    /// xorshift64*: deterministic, no crate.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n.max(1) as u64) as usize
        }

        fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
            items[self.below(items.len())]
        }
    }

    const ARTISTS: &[&str] = &[
        "Aster Lane",
        "aster lane",
        "ASTER LANE ",
        " Aster Lane",
        "Mara Velden",
        "İlkay Şahin",
        "ilkay şahin",
        "Işık",
        "ışık",
        "Straße",
        "Strasse",
        "STRASSE",
        "",
        "  ",
        "Track 2",
        "Track 10",
        "track 02",
        "007",
        "7",
        "a",
        "A",
        "Unknown artist",
        "ǅemal",
        "x\u{307}y",
    ];
    const ALBUMS: &[&str] = &[
        "Low Tide Radio",
        "low tide radio",
        "Glass Orchard",
        "Kıyı",
        "KIYI",
        "",
        " ",
        "Vol. 2",
        "Vol. 10",
        "vol. 02",
        "ß",
        "ss",
        "x",
        "Σίσυφος",
        "σίσυφοσ",
    ];
    const GENRES: &[&str] = &["Jazz", "jazz", "Dream Pop", "", "Rock", "rock "];
    const YEARS: &[&str] = &["2019", "2019 ", "2016", "", "0", "00", "1999"];
    const DETAILS: &[&str] = &["2019", "", "2020", "Northern Static", "1999"];
    const ROOTS: &[&str] = &["C:\\Music", "c:\\music", "D:\\Archive", "D:\\Archive\\"];
    const DIRS: &[&str] = &["A", "a", "B", "Live", "live", "CD 1", "CD 10", "CD 2", ""];
    const QUERIES: &[&str] = &[
        "", " ", "a", "A", "st", "ı", "I", "İ", "unknown", "zz", "ss", "ß", "2", "lane", "ışık",
        "low tide", "vol", "σ", "music", "c:\\", "live", "0",
    ];
    const STATIONS: &[(&str, &str)] = &[
        ("u1", "Harbour FM"),
        ("u2", "Night Ferry"),
        ("", "No uuid"),
        ("u1", "Harbour again"),
    ];

    fn random_entries(rng: &mut Rng, view: View) -> Vec<Entry> {
        let count = rng.below(40);
        (0..count)
            .map(|_| {
                let path: Vec<String> = match view {
                    View::ArtistAlbum => vec![rng.pick(ARTISTS), rng.pick(ALBUMS)],
                    View::GenreArtistAlbum => {
                        vec![rng.pick(GENRES), rng.pick(ARTISTS), rng.pick(ALBUMS)]
                    }
                    View::YearAlbum => vec![rng.pick(YEARS), rng.pick(ALBUMS)],
                    View::Folder => {
                        let mut p = vec![rng.pick(ROOTS)];
                        for _ in 0..rng.below(4) {
                            p.push(rng.pick(DIRS));
                        }
                        p
                    }
                }
                .into_iter()
                .map(String::from)
                .collect();
                Entry {
                    path,
                    detail: rng.pick(DETAILS).to_string(),
                    tracks: 1 + rng.below(20) as u32,
                }
            })
            .collect()
    }

    fn random_radio(rng: &mut Rng) -> Vec<(String, String)> {
        STATIONS
            .iter()
            .filter(|_| rng.below(2) == 0)
            .map(|(u, n)| (u.to_string(), n.to_string()))
            .collect()
    }

    /// Everything the tree shows or answers.
    fn state(t: &Tree) -> Vec<String> {
        let mut out: Vec<String> = (0..t.row_count())
            .map(|i| format!("{:?} {:?} {}", t.row(i), t.row_pick(i), t.row_is_leaf(i)))
            .collect();
        out.push(format!(
            "{:?} {:?} {:?} {} {} {} {:?}",
            t.selected_row(),
            t.selected_pick(),
            t.selected_label(),
            t.selected_tracks(),
            t.filtering(),
            t.no_matches(),
            t.view(),
        ));
        out
    }

    fn reference_state(t: &reference::Tree) -> Vec<String> {
        let mut out: Vec<String> = (0..t.row_count())
            .map(|i| format!("{:?} {:?} {}", t.row(i), t.row_pick(i), t.row_is_leaf(i)))
            .collect();
        out.push(format!(
            "{:?} {:?} {:?} {} {} {} {:?}",
            t.selected_row(),
            t.selected_pick(),
            t.selected_label(),
            t.selected_tracks(),
            t.filtering(),
            t.no_matches(),
            t.view(),
        ));
        out
    }

    #[test]
    fn behaves_like_the_tree_before_faz_17() {
        let navs = [
            Nav::Up,
            Nav::Down,
            Nav::PageUp,
            Nav::PageDown,
            Nav::Home,
            Nav::End,
            Nav::Left,
            Nav::Right,
        ];
        for seed in 1..=60u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let mut view = View::ALL[rng.below(4)];
            let mut entries = random_entries(&mut rng, view);
            let radio = random_radio(&mut rng);
            let mut new = Tree::new(view, &entries, &radio);
            let mut old = reference::Tree::new(view, &entries, &radio);
            assert_eq!(state(&new), reference_state(&old), "seed {seed}: build");
            for step in 0..120 {
                let rows = new.row_count();
                let (a, b) = match rng.below(9) {
                    0 | 1 => {
                        let i = rng.below(rows + 1);
                        (new.toggle_row(i), old.toggle_row(i))
                    }
                    2 => {
                        let i = rng.below(rows + 1);
                        (new.select_row(i), old.select_row(i))
                    }
                    3 => {
                        let nav = navs[rng.below(navs.len())];
                        let page = rng.below(5);
                        (new.key_nav(nav, page), old.key_nav(nav, page))
                    }
                    4 => {
                        let q = rng.pick(QUERIES);
                        new.set_filter(q);
                        old.set_filter(q);
                        (true, true)
                    }
                    5 => {
                        if rng.below(3) == 0 {
                            view = View::ALL[rng.below(4)];
                            entries = random_entries(&mut rng, view);
                        } else {
                            entries.retain(|_| rng.below(5) != 0);
                            entries.extend(random_entries(&mut rng, view).into_iter().take(5));
                        }
                        let radio = random_radio(&mut rng);
                        new.set_entries(view, &entries, &radio);
                        old.set_entries(view, &entries, &radio);
                        (true, true)
                    }
                    6 => {
                        let radio = random_radio(&mut rng);
                        new.set_radio(&radio);
                        old.set_radio(&radio);
                        (true, true)
                    }
                    _ => {
                        let path: Vec<String> = match entries.get(rng.below(entries.len() + 1)) {
                            Some(e) => {
                                let keep = 1 + rng.below(e.path.len());
                                let mut p = e.path[..keep].to_vec();
                                if rng.below(4) == 0 {
                                    // Another spelling of the same values.
                                    p = p.iter().map(|v| v.to_uppercase()).collect();
                                }
                                p
                            }
                            None => vec![rng.pick(ARTISTS).to_string()],
                        };
                        let path: Vec<&str> = path.iter().map(String::as_str).collect();
                        let select = rng.below(2) == 0;
                        (new.reveal(&path, select), old.reveal(&path, select))
                    }
                };
                assert_eq!(a, b, "seed {seed} step {step}: result");
                assert_eq!(
                    state(&new),
                    reference_state(&old),
                    "seed {seed} step {step}"
                );
            }
        }
    }

    #[test]
    fn demo_trees_match_the_reference_in_every_view() {
        let demo = crate::app::fixture::build();
        let tracks: Vec<&TrackInfo> = demo.store.iter().map(|t| t.as_ref()).collect();
        let roots = vec![crate::app::fixture::MUSIC_ROOT.to_string()];
        for view in View::ALL {
            let entries = entries_from(view, &tracks, &roots);
            let mut new = Tree::new(view, &entries, &[]);
            let mut old = reference::Tree::new(view, &entries, &[]);
            // Everything open.
            for _ in 0..4 {
                for i in (0..new.row_count()).rev() {
                    if new.row(i).is_some_and(|r| r.arrow == Arrow::Collapsed) {
                        assert_eq!(new.toggle_row(i), old.toggle_row(i));
                    }
                }
            }
            assert_eq!(state(&new), reference_state(&old), "{view:?}");
            for q in QUERIES {
                new.set_filter(q);
                old.set_filter(q);
                assert_eq!(state(&new), reference_state(&old), "{view:?} {q:?}");
            }
        }
    }
}

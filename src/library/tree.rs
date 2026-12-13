//! The library tree of layout B (README §7.5 "Ağaç (B)"): the four views, nodes
//! grouped from library rows, expansion, search filtering, selection and the
//! visible rows. Pure data; drawing lives in `ui::widgets::tree`.

use std::collections::{HashMap, HashSet};

use crate::library::query::fold;
use crate::library::track::TrackInfo;
use crate::util::text::natural_cmp;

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

    pub fn label(self) -> &'static str {
        match self {
            View::ArtistAlbum => "Artist \u{203A} Album",
            View::GenreArtistAlbum => "Genre \u{203A} Artist \u{203A} Album",
            View::YearAlbum => "Year \u{203A} Album",
            View::Folder => "Folder",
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

    /// Label of an empty value at grouping level `level` (0 = outermost).
    fn unknown(self, level: usize) -> &'static str {
        let fields: &[&str] = match self {
            View::ArtistAlbum => &["Unknown artist", "Unknown album"],
            View::GenreArtistAlbum => &["Unknown genre", "Unknown artist", "Unknown album"],
            View::YearAlbum => &["Unknown year", "Unknown album"],
            View::Folder => &["Unknown folder"],
        };
        fields[level.min(fields.len() - 1)]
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

#[derive(Clone, Debug)]
struct Node {
    key: Key,
    label: String,
    /// Raw value of this level (first variant seen).
    raw: String,
    folded: String,
    detail: String,
    level: usize,
    parent: Option<usize>,
    children: Vec<usize>,
    /// Album leaves (Folder view: folders with tracks) at or below the node.
    leaves: u32,
    tracks: u32,
    /// Part of the library (not the Radio branch).
    library: bool,
}

struct Filter {
    query: String,
    shown: Vec<bool>,
    expanded: HashSet<Key>,
    /// The selection from before the filter; it comes back when the filter ends
    /// and nothing else was picked meanwhile.
    before: Option<Key>,
}

/// The tree with its state.
pub struct Tree {
    view: View,
    nodes: Vec<Node>,
    /// Top-level nodes: All Music, Radio.
    top: Vec<usize>,
    expanded: HashSet<Key>,
    filter: Option<Filter>,
    rows: Vec<usize>,
    selected: Option<usize>,
}

impl Default for Tree {
    fn default() -> Tree {
        Tree::new(View::default(), &[], &[])
    }
}

/// Empty values sort after the others; the rest in natural order.
fn cmp_values(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, false) => std::cmp::Ordering::Greater,
        (false, true) => std::cmp::Ordering::Less,
        _ => natural_cmp(a, b),
    }
}

/// `folded` with every ASCII digit run written as the number of its significant
/// digits (three digits) followed by them: plain string order of these keys is the
/// order [`natural_cmp`] gives the folded texts, without folding both texts again on
/// every comparison (a 150,000-track library sorts ~16,000 albums). `None` for a run
/// of 1,000 significant digits or more.
fn natural_key(folded: &str) -> Option<String> {
    use std::fmt::Write;
    let mut out = String::with_capacity(folded.len() + 8);
    let mut rest = folded;
    while let Some(start) = rest.find(|c: char| c.is_ascii_digit()) {
        out.push_str(&rest[..start]);
        let run = &rest[start..];
        let len = run.find(|c: char| !c.is_ascii_digit()).unwrap_or(run.len());
        let digits = run[..len].trim_start_matches('0');
        if digits.len() > 999 {
            return None;
        }
        // A digit run against any other character still compares like a digit: the
        // key starts with one too.
        let _ = write!(out, "{:03}{digits}", digits.len());
        rest = &run[len..];
    }
    out.push_str(rest);
    Some(out)
}

/// Empty, [`natural_key`] of the folded text, raw text.
type ValueKey<'a> = (bool, String, &'a str);

/// Sort key of one grouping value, ordered like [`cmp_values`]: empty last, then
/// natural order of the text folded as [`natural_cmp`] folds it, then the raw text
/// (as it breaks ties).
fn value_key(raw: &str) -> Option<ValueKey<'_>> {
    let folded = crate::util::text::fold(raw);
    Some((raw.is_empty(), natural_key(&folded)?, raw))
}

/// `entries` with a path, sorted level by level with [`cmp_values`] (a shorter path
/// first when one is a prefix of the other).
fn sorted_entries(entries: &[Entry]) -> Vec<&Entry> {
    let mut sorted: Vec<&Entry> = entries.iter().filter(|e| !e.path.is_empty()).collect();
    let keys: Option<Vec<Vec<ValueKey>>> = sorted
        .iter()
        .map(|e| e.path.iter().map(|v| value_key(v)).collect())
        .collect();
    match keys {
        Some(keys) => {
            // Keys computed once per entry (stable, like `sort_by`).
            let mut order: Vec<usize> = (0..sorted.len()).collect();
            order.sort_by(|&a, &b| keys[a].cmp(&keys[b]));
            order.into_iter().map(|i| sorted[i]).collect()
        }
        None => {
            sorted.sort_by(|a, b| {
                for (x, y) in a.path.iter().zip(&b.path) {
                    let o = cmp_values(x, y);
                    if o.is_ne() {
                        return o;
                    }
                }
                a.path.len().cmp(&b.path.len())
            });
            sorted
        }
    }
}

/// Appends the Radio branch (README §14.3: favourites, then Browse…) to `nodes`;
/// returns the Radio node.
fn push_radio(nodes: &mut Vec<Node>, radio: &[(String, String)]) -> usize {
    let radio_node = nodes.len();
    nodes.push(Node {
        key: Key::Radio,
        label: "Radio".into(),
        raw: String::new(),
        folded: String::new(),
        detail: String::new(),
        level: 0,
        parent: None,
        children: Vec::new(),
        leaves: 0,
        tracks: 0,
        library: false,
    });
    let browse = std::iter::once((String::new(), "Browse\u{2026}".to_string()));
    for (uuid, name) in radio.iter().cloned().chain(browse) {
        let n = nodes.len();
        let key = if uuid.is_empty() {
            Key::Browse
        } else {
            Key::Station(uuid.clone())
        };
        nodes.push(Node {
            key,
            folded: fold(&name),
            label: name,
            raw: uuid,
            detail: String::new(),
            level: 1,
            parent: Some(radio_node),
            children: Vec::new(),
            leaves: 0,
            tracks: 0,
            library: false,
        });
        nodes[radio_node].children.push(n);
    }
    radio_node
}

fn plural(n: u32, one: &str, many: &str) -> String {
    let n_text = crate::util::text::format_thousands(n as u64);
    if n == 1 {
        format!("{n_text} {one}")
    } else {
        format!("{n_text} {many}")
    }
}

impl Tree {
    /// A tree of `entries` with the favourite stations `radio` (uuid, name).
    /// All Music starts expanded.
    pub fn new(view: View, entries: &[Entry], radio: &[(String, String)]) -> Tree {
        let mut t = Tree {
            view,
            nodes: Vec::new(),
            top: Vec::new(),
            expanded: HashSet::from([Key::All]),
            filter: None,
            rows: Vec::new(),
            selected: None,
        };
        t.build(entries, radio);
        t.refresh_rows();
        t
    }

    pub fn view(&self) -> View {
        self.view
    }

    /// New library contents (or a new view): expansion and selection are kept
    /// where the nodes still exist; a new view starts collapsed again.
    pub fn set_entries(&mut self, view: View, entries: &[Entry], radio: &[(String, String)]) {
        let selected = self.selected.map(|i| self.nodes[i].key.clone());
        if view != self.view {
            self.view = view;
            self.expanded = HashSet::from([Key::All]);
        }
        self.build(entries, radio);
        self.selected = selected.and_then(|k| self.find(&k));
        if let Some(f) = self.filter.take() {
            self.apply_filter(&f.query, f.before);
        }
        self.refresh_rows();
    }

    fn build(&mut self, entries: &[Entry], radio: &[(String, String)]) {
        let view = self.view;
        let sorted = sorted_entries(entries);
        let mut nodes = vec![Node {
            key: Key::All,
            label: "All Music".into(),
            raw: String::new(),
            folded: String::new(),
            detail: String::new(),
            level: 0,
            parent: None,
            children: Vec::new(),
            leaves: 0,
            tracks: 0,
            library: true,
        }];
        // (parent node, folded value) → child: the node of a folded path, found without
        // building the path for every level of every entry.
        let mut index: HashMap<(usize, String), usize> = HashMap::new();
        for e in sorted {
            let mut parent = 0;
            for (level, raw) in e.path.iter().enumerate() {
                let at = (parent, fold(raw.trim()));
                let node = match index.get(&at) {
                    Some(&n) => n,
                    None => {
                        let n = nodes.len();
                        // The key is the folded path from the top (`Key::Path`),
                        // allocated at its final length.
                        let mut path = Vec::with_capacity(level + 1);
                        if let Key::Path(p) = &nodes[parent].key {
                            path.extend(p.iter().cloned());
                        }
                        path.push(at.1.clone());
                        let label = if raw.trim().is_empty() {
                            view.unknown(level).to_string()
                        } else {
                            raw.clone()
                        };
                        nodes.push(Node {
                            key: Key::Path(path),
                            folded: fold(&label),
                            label,
                            raw: raw.clone(),
                            detail: String::new(),
                            level: level + 1,
                            parent: Some(parent),
                            children: Vec::new(),
                            leaves: 0,
                            tracks: 0,
                            library: true,
                        });
                        nodes[parent].children.push(n);
                        index.insert(at, n);
                        n
                    }
                };
                parent = node;
            }
            // `parent` is now the entry's own node.
            let leaf = parent;
            let first = nodes[leaf].leaves == 0;
            if first && nodes[leaf].detail.is_empty() {
                nodes[leaf].detail = e.detail.clone();
            }
            let mut up = Some(leaf);
            while let Some(n) = up {
                if first {
                    nodes[n].leaves += 1;
                }
                nodes[n].tracks += e.tracks;
                up = nodes[n].parent;
            }
        }
        // Details: counts for groups (Folder: tracks everywhere), years for albums.
        for n in nodes.iter_mut() {
            if n.key == Key::All {
                n.detail = match view {
                    View::Folder => plural(n.tracks, "track", "tracks"),
                    _ => plural(n.leaves, "album", "albums"),
                };
            } else if view == View::Folder {
                n.detail = crate::util::text::format_thousands(n.tracks as u64);
            } else if !n.children.is_empty() {
                n.detail = crate::util::text::format_thousands(n.leaves as u64);
            }
        }
        let radio_node = push_radio(&mut nodes, radio);
        self.nodes = nodes;
        self.top = vec![0, radio_node];
    }

    /// New favourite stations (uuid, name): only the Radio branch is rebuilt;
    /// expansion, selection and a running filter are kept.
    pub fn set_radio(&mut self, radio: &[(String, String)]) {
        let Some(&radio_node) = self.top.get(1) else {
            return;
        };
        let selected = self.selected.map(|i| self.nodes[i].key.clone());
        let mut nodes = std::mem::take(&mut self.nodes);
        nodes.truncate(radio_node);
        let radio_node = push_radio(&mut nodes, radio);
        self.nodes = nodes;
        self.top = vec![0, radio_node];
        self.selected = selected.and_then(|k| self.find(&k));
        if let Some(f) = self.filter.take() {
            self.apply_filter(&f.query, f.before);
        }
        self.refresh_rows();
    }

    fn find(&self, key: &Key) -> Option<usize> {
        self.nodes.iter().position(|n| &n.key == key)
    }

    fn is_expanded(&self, n: usize) -> bool {
        let key = &self.nodes[n].key;
        match &self.filter {
            Some(f) => f.expanded.contains(key),
            None => self.expanded.contains(key),
        }
    }

    fn is_shown(&self, n: usize) -> bool {
        self.filter.as_ref().is_none_or(|f| f.shown[n])
    }

    fn refresh_rows(&mut self) {
        let mut rows = Vec::new();
        let mut stack: Vec<usize> = self.top.iter().rev().copied().collect();
        while let Some(n) = stack.pop() {
            if !self.is_shown(n) {
                continue;
            }
            rows.push(n);
            if self.is_expanded(n) {
                stack.extend(self.nodes[n].children.iter().rev());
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
                    let mut up = self.nodes[s].parent;
                    while let Some(p) = up {
                        self.expanded.insert(self.nodes[p].key.clone());
                        up = self.nodes[p].parent;
                    }
                }
                None => self.selected = before.and_then(|k| self.find(&k)),
            }
        } else {
            let before = match &self.filter {
                Some(f) => f.before.clone(),
                None => self.selected.map(|n| self.nodes[n].key.clone()),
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
        let mut shown = vec![false; self.nodes.len()];
        let mut expanded = HashSet::new();
        // (node, an ancestor matched) in preorder; post-order fix-ups below.
        fn visit(
            t: &Tree,
            n: usize,
            q: &str,
            under_match: bool,
            shown: &mut [bool],
            expanded: &mut HashSet<Key>,
        ) -> bool {
            let node = &t.nodes[n];
            let matched = n != 0 && node.folded.contains(q);
            let mut any = matched;
            for &c in &node.children {
                any |= visit(t, c, q, under_match || matched, shown, expanded);
            }
            if any || under_match {
                shown[n] = true;
            }
            // Matches and the way to them come expanded.
            if any && !node.children.is_empty() {
                expanded.insert(node.key.clone());
            }
            any
        }
        visit(self, 0, q, false, &mut shown, &mut expanded);
        self.filter = Some(Filter {
            query: q.to_string(),
            shown,
            expanded,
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

    pub fn row(&self, i: usize) -> Option<Row<'_>> {
        let &n = self.rows.get(i)?;
        let node = &self.nodes[n];
        let visible_children = node.children.iter().any(|&c| self.is_shown(c));
        let arrow = if !visible_children {
            Arrow::None
        } else if self.is_expanded(n) {
            Arrow::Expanded
        } else {
            Arrow::Collapsed
        };
        Some(Row {
            level: node.level,
            label: &node.label,
            detail: &node.detail,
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

    fn ancestors_expanded(&self, n: usize) -> bool {
        let mut up = self.nodes[n].parent;
        while let Some(p) = up {
            if !self.is_expanded(p) {
                return false;
            }
            up = self.nodes[p].parent;
        }
        true
    }

    fn expanded_set(&mut self) -> &mut HashSet<Key> {
        match &mut self.filter {
            Some(f) => &mut f.expanded,
            None => &mut self.expanded,
        }
    }

    /// Opens or closes the node of row `i`; a selection inside a closed node
    /// moves to it.
    pub fn toggle_row(&mut self, i: usize) -> bool {
        let Some(&n) = self.rows.get(i) else {
            return false;
        };
        if self.nodes[n].children.is_empty() {
            return false;
        }
        let key = self.nodes[n].key.clone();
        let set = self.expanded_set();
        if !set.remove(&key) {
            set.insert(key);
        }
        if let Some(s) = self.selected {
            if !self.ancestors_expanded(s) {
                self.selected = Some(n);
            }
        }
        self.refresh_rows();
        true
    }

    fn set_expanded(&mut self, n: usize, open: bool) -> bool {
        if self.nodes[n].children.is_empty() || self.is_expanded(n) == open {
            return false;
        }
        let key = self.nodes[n].key.clone();
        let set = self.expanded_set();
        if open {
            set.insert(key);
        } else {
            set.remove(&key);
        }
        self.refresh_rows();
        true
    }

    /// Expands the nodes along `path` (raw values) and selects the last one —
    /// for restoring state and for the demo fixture.
    pub fn reveal(&mut self, path: &[&str], select: bool) -> bool {
        let mut folded = Vec::new();
        let mut node = 0;
        for v in path {
            folded.push(fold(v.trim()));
            match self.find(&Key::Path(folded.clone())) {
                Some(n) => node = n,
                None => return false,
            }
        }
        let mut up = self.nodes[node].parent;
        while let Some(p) = up {
            let key = self.nodes[p].key.clone();
            self.expanded_set().insert(key);
            up = self.nodes[p].parent;
        }
        if !select {
            let key = self.nodes[node].key.clone();
            self.expanded_set().insert(key);
        } else {
            self.selected = Some(node);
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
                match self.nodes[n].parent {
                    Some(p) => self.rows.iter().position(|&x| x == p).unwrap_or(r),
                    None => r,
                }
            }
            (Nav::Right, Some(r)) => {
                let n = self.rows[r];
                if self.set_expanded(n, true) {
                    return false;
                }
                if self.is_expanded(n)
                    && r + 1 < count
                    && self.nodes[self.rows[r + 1]].parent == Some(n)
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
            .is_some_and(|&n| self.nodes[n].children.is_empty())
    }

    fn pick(&self, n: usize) -> Option<Pick> {
        let node = &self.nodes[n];
        Some(match &node.key {
            Key::All => Pick::All,
            Key::Radio => Pick::Radio,
            Key::Browse => Pick::Browse,
            Key::Station(uuid) => Pick::Station(uuid.clone()),
            Key::Path(_) => {
                let mut values = vec![node.raw.clone()];
                let mut up = node.parent;
                while let Some(p) = up.filter(|&p| p != 0) {
                    values.push(self.nodes[p].raw.clone());
                    up = self.nodes[p].parent;
                }
                values.reverse();
                Pick::Group(self.view, values)
            }
        })
    }

    /// Label of the selected node ("All Music", an artist, an album…).
    pub fn selected_label(&self) -> Option<&str> {
        self.selected.map(|n| self.nodes[n].label.as_str())
    }

    /// Tracks below the selected node (0 for the Radio branch).
    pub fn selected_tracks(&self) -> u32 {
        self.selected
            .filter(|&n| self.nodes[n].library)
            .map(|n| self.nodes[n].tracks)
            .unwrap_or(0)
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
}

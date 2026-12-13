//! The library tree before Faz 17 — one heap node per value with its key, label,
//! folded label and detail as strings — kept unchanged (apart from the English
//! texts written in) as the reference `tree::tests` compares the compact tree with.

use std::collections::{HashMap, HashSet};

use super::{Arrow, Entry, Key, Nav, Pick, Row, View};
use crate::library::query::fold;
use crate::util::text::natural_cmp;

/// Label of an empty value at grouping level `level` (0 = outermost).
fn unknown(view: View, level: usize) -> &'static str {
    let fields: &[&str] = match view {
        View::ArtistAlbum => &["Unknown artist", "Unknown album"],
        View::GenreArtistAlbum => &["Unknown genre", "Unknown artist", "Unknown album"],
        View::YearAlbum => &["Unknown year", "Unknown album"],
        View::Folder => &["Unknown folder"],
    };
    fields[level.min(fields.len() - 1)]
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
                            unknown(view, level).to_string()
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

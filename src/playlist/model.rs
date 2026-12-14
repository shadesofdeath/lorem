//! Playlist model: track ids plus selection, focus and view state.

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    Normal,
    /// Autoplaylist (§10.4): query + sort field, read-only contents.
    Auto { query: String, sort: String },
    /// Fed by the B library tree (§7.5).
    LibrarySelection,
    /// Temporary playlist of the radio browser (§14.2).
    Radio,
}

/// `name` without the " (auto)" an autoplaylist's tab label adds (in any
/// interface language), so a typed label does not get it twice.
pub fn strip_auto_suffix(name: &str) -> &str {
    let mut out = name;
    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Tr] {
        let label = crate::i18n::text_in(lang, "controller.auto_label");
        if let Some(suffix) = label.strip_prefix("{name}") {
            if let Some(rest) = out.strip_suffix(suffix) {
                out = rest;
                break;
            }
        }
    }
    out.trim_end()
}

#[derive(Clone, Debug, Default)]
pub struct Playlist {
    pub name: String,
    pub kind: Kind,
    pub items: Vec<u32>,
    sel: Vec<bool>,
    pub focus: Option<usize>,
    pub anchor: Option<usize>,
    /// Vertical scroll offset in content pixels.
    pub scroll_y: i64,
    /// Sorted column key and direction (descending) as shown in the header.
    pub sort: Option<(String, bool)>,
    /// File stem used for `playlists\<n>.m3u8`.
    pub file_id: u32,
    /// When the playlist was made (Unix seconds, Faz 40: the playlist
    /// manager's "Date created" order); 0 = unknown, older than any.
    pub created: u64,
    pub dirty: bool,
    /// Bumped on every change of `items` (view caches compare it).
    rev: u64,
}

impl Playlist {
    pub fn new(name: &str) -> Playlist {
        Playlist {
            name: name.to_string(),
            ..Default::default()
        }
    }

    pub fn with_items(name: &str, items: Vec<u32>) -> Playlist {
        let n = items.len();
        Playlist {
            name: name.to_string(),
            items,
            sel: vec![false; n],
            ..Default::default()
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// Marks the item list as changed.
    pub fn touch(&mut self) {
        self.rev = self.rev.wrapping_add(1);
        self.dirty = true;
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn is_read_only(&self) -> bool {
        matches!(self.kind, Kind::Auto { .. })
    }

    /// Tab label (autoplaylists get " (auto)" in the interface language, §18).
    pub fn label(&self) -> String {
        match self.kind {
            Kind::Auto { .. } => crate::t!("controller.auto_label", name = self.name),
            _ => self.name.clone(),
        }
    }

    fn fix_sel_len(&mut self) {
        if self.sel.len() != self.items.len() {
            self.sel.resize(self.items.len(), false);
        }
    }

    pub fn is_selected(&self, i: usize) -> bool {
        self.sel.get(i).copied().unwrap_or(false)
    }

    pub fn selected(&self) -> Vec<usize> {
        self.sel
            .iter()
            .enumerate()
            .filter_map(|(i, &s)| if s { Some(i) } else { None })
            .collect()
    }

    pub fn selected_count(&self) -> usize {
        self.sel.iter().filter(|&&s| s).count()
    }

    pub fn first_selected(&self) -> Option<usize> {
        self.sel.iter().position(|&s| s)
    }

    pub fn clear_selection(&mut self) {
        self.sel.iter_mut().for_each(|s| *s = false);
    }

    pub fn set_selected(&mut self, i: usize, on: bool) {
        self.fix_sel_len();
        if let Some(s) = self.sel.get_mut(i) {
            *s = on;
        }
    }

    pub fn select_all(&mut self) {
        self.fix_sel_len();
        self.sel.iter_mut().for_each(|s| *s = true);
    }

    pub fn invert_selection(&mut self) {
        self.fix_sel_len();
        self.sel.iter_mut().for_each(|s| *s = !*s);
    }

    pub fn select_range(&mut self, a: usize, b: usize, on: bool) {
        self.fix_sel_len();
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        for i in lo..=hi.min(self.items.len().saturating_sub(1)) {
            if let Some(s) = self.sel.get_mut(i) {
                *s = on;
            }
        }
    }

    /// Plain click: select only `i`, focus and anchor it.
    pub fn click(&mut self, i: usize) {
        if i >= self.items.len() {
            return;
        }
        self.clear_selection();
        self.set_selected(i, true);
        self.focus = Some(i);
        self.anchor = Some(i);
    }

    /// Ctrl+click: toggle `i`.
    pub fn ctrl_click(&mut self, i: usize) {
        if i >= self.items.len() {
            return;
        }
        let on = !self.is_selected(i);
        self.set_selected(i, on);
        self.focus = Some(i);
        self.anchor = Some(i);
    }

    /// Shift(+Ctrl) click: select the range from the anchor.
    pub fn shift_click(&mut self, i: usize, keep: bool) {
        if i >= self.items.len() {
            return;
        }
        let a = self.anchor.unwrap_or(i).min(self.items.len() - 1);
        if !keep {
            self.clear_selection();
        }
        self.select_range(a, i, true);
        self.focus = Some(i);
    }

    /// Replaces the whole item list, keeping nothing selected.
    pub fn set_items(&mut self, items: Vec<u32>) {
        self.sel = vec![false; items.len()];
        self.items = items;
        self.focus = None;
        self.anchor = None;
        self.touch();
    }

    /// Inserts ids at `at` (clamped); the new items become the selection.
    pub fn insert(&mut self, at: usize, ids: &[u32]) -> usize {
        self.fix_sel_len();
        let at = at.min(self.items.len());
        self.clear_selection();
        self.items.splice(at..at, ids.iter().copied());
        self.sel
            .splice(at..at, std::iter::repeat_n(true, ids.len()));
        if let Some(f) = self.focus {
            if f >= at {
                self.focus = Some(f + ids.len());
            }
        }
        self.touch();
        at
    }

    /// Removes the items at the given (any order) indices.
    pub fn remove_indices(&mut self, idx: &[usize]) {
        if idx.is_empty() {
            return;
        }
        self.fix_sel_len();
        let mut kill = vec![false; self.items.len()];
        for &i in idx {
            if let Some(k) = kill.get_mut(i) {
                *k = true;
            }
        }
        let focus = self.focus;
        let mut new_focus = None;
        let mut items = Vec::with_capacity(self.items.len());
        let mut sel = Vec::with_capacity(self.items.len());
        for (i, (&id, &s)) in self.items.iter().zip(self.sel.iter()).enumerate() {
            if kill.get(i).copied().unwrap_or(false) {
                continue;
            }
            if let Some(f) = focus {
                if i >= f && new_focus.is_none() {
                    new_focus = Some(items.len());
                }
            }
            items.push(id);
            sel.push(s);
        }
        self.items = items;
        self.sel = sel;
        self.focus = match new_focus {
            Some(f) => Some(f),
            None if !self.items.is_empty() && focus.is_some() => Some(self.items.len() - 1),
            None => None,
        };
        self.anchor = self.focus;
        self.touch();
    }

    /// Selection flags (for undo snapshots and persistence of the view).
    pub fn selection_flags(&self) -> &[bool] {
        &self.sel
    }

    pub fn set_selection_flags(&mut self, flags: Vec<bool>) {
        self.sel = flags;
        self.fix_sel_len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_ops() {
        let mut p = Playlist::with_items("x", (0..10).collect());
        p.click(2);
        assert_eq!(p.selected(), vec![2]);
        p.ctrl_click(5);
        assert_eq!(p.selected(), vec![2, 5]);
        p.shift_click(7, false);
        assert_eq!(p.selected(), vec![5, 6, 7]);
        p.shift_click(3, true);
        assert_eq!(p.selected(), vec![3, 4, 5, 6, 7]);
        p.invert_selection();
        assert_eq!(p.selected_count(), 5);
        p.select_all();
        assert_eq!(p.selected_count(), 10);
    }

    #[test]
    fn insert_and_remove() {
        let mut p = Playlist::with_items("x", vec![10, 11, 12]);
        p.click(1);
        p.insert(1, &[20, 21]);
        assert_eq!(p.items, vec![10, 20, 21, 11, 12]);
        assert_eq!(p.selected(), vec![1, 2]);
        assert_eq!(p.focus, Some(3));
        p.remove_indices(&[1, 2]);
        assert_eq!(p.items, vec![10, 11, 12]);
        assert_eq!(p.focus, Some(1));
        p.remove_indices(&[0, 1, 2]);
        assert!(p.is_empty());
        assert_eq!(p.focus, None);
    }

    #[test]
    fn auto_label_and_suffix() {
        let mut p = Playlist::new("Jazz");
        assert_eq!(p.label(), "Jazz");
        p.kind = Kind::Auto {
            query: "genre IS jazz".into(),
            sort: String::new(),
        };
        assert_eq!(p.label(), "Jazz (auto)");
        let tr = crate::i18n::text_in(crate::i18n::Lang::Tr, "controller.auto_label");
        assert_eq!(
            crate::i18n::format(tr, &[("name", &"Caz")]),
            "Caz (otomatik)"
        );
        assert_eq!(strip_auto_suffix("Jazz (auto)"), "Jazz");
        assert_eq!(strip_auto_suffix("Jazz  (auto)"), "Jazz");
        assert_eq!(strip_auto_suffix("Caz (otomatik)"), "Caz");
        assert_eq!(strip_auto_suffix("Auto (2)"), "Auto (2)");
    }
}

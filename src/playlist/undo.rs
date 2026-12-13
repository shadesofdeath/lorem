//! Per-playlist undo/redo (README §15 "Undo/redo": 50 steps per playlist for
//! add, remove, move, sort, crop, paste, remove dead / duplicates).
//!
//! Callers describe each change with an [`Edit`]. The history keeps compact
//! diffs, and each stack entry holds only what is needed to revert it: undoing
//! an insert needs only its position and length, because the ids are still in
//! the playlist. A [`Edit::Replace`] is trimmed to the window that actually
//! changed, so moving a few rows of a large playlist stays cheap.
//!
//! Undo and redo go through the [`Playlist`] API, so `rev()` changes and the
//! playlist becomes dirty. Afterwards the affected items are the selection and
//! the focus (and anchor) is on the first of them. When the affected items
//! are gone (undoing an insert, redoing a remove), nothing is selected and the
//! focus goes to the row now at their position. A replace keeps the same track
//! ids selected; with nothing selected, the focus follows the focused track.
//!
//! Every change of `items` must go through the history ([`History::record`]
//! or [`History::apply`]). After any other change call [`History::clear`]:
//! stored positions would no longer match. A history that does not match its
//! playlist never panics, but undo results are then unspecified.

use super::model::Playlist;
use std::collections::{HashMap, VecDeque};

/// Undo steps kept per playlist; older steps are dropped.
pub const MAX_STEPS: usize = 50;

/// One change of a playlist's items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    /// `ids` were inserted at index `at` (add, paste, drop); record the index
    /// [`Playlist::insert`] returned.
    Insert { at: usize, ids: Vec<u32> },
    /// Items were removed: `(original index, id)` in ascending index order
    /// (remove, crop, remove dead items / duplicates). See [`Edit::remove`].
    Remove { removed: Vec<(usize, u32)> },
    /// The item list was rearranged (sort, randomize, reverse, move).
    Replace { before: Vec<u32>, after: Vec<u32> },
}

impl Edit {
    /// The [`Edit::Remove`] for removing the indices `idx` from `items`. The
    /// indices may come in any order; repeated and out-of-range indices are
    /// ignored.
    pub fn remove(items: &[u32], idx: &[usize]) -> Edit {
        let mut idx: Vec<usize> = idx.iter().copied().filter(|&i| i < items.len()).collect();
        idx.sort_unstable();
        idx.dedup();
        Edit::Remove {
            removed: idx
                .into_iter()
                .filter_map(|i| items.get(i).map(|&id| (i, id)))
                .collect(),
        }
    }
}

/// Undo and redo stacks of one playlist.
#[derive(Clone, Debug, Default)]
pub struct History {
    /// Changes that revert recorded edits, oldest first.
    undo: VecDeque<Change>,
    /// Changes that redo undone edits, most recently undone last.
    redo: Vec<Change>,
}

impl History {
    pub fn new() -> History {
        History::default()
    }

    /// Records an edit that has already been applied to the playlist. Clears
    /// the redo stack and keeps at most [`MAX_STEPS`] undo steps. Edits that
    /// change nothing (no ids, `before == after`) are ignored.
    pub fn record(&mut self, e: Edit) {
        if let Some(c) = inverse_of(e) {
            self.push_undo(c);
            self.redo.clear();
        }
    }

    /// Applies `e` to `p` and records it, with the same selection rules as
    /// redo: inserted items are selected, a replace keeps the selected track
    /// ids selected. For [`Edit::Remove`] only the indices are used, for
    /// [`Edit::Replace`] only `after` (compared with the current items).
    /// Returns `false`, and records nothing, when `e` changes nothing.
    pub fn apply(&mut self, p: &mut Playlist, e: Edit) -> bool {
        let Some(forward) = forward_of(e, &p.items) else {
            return false;
        };
        let inverse = forward.apply(p);
        self.push_undo(inverse);
        self.redo.clear();
        true
    }

    /// Reverts the last recorded edit; `false` when there is nothing to undo.
    pub fn undo(&mut self, p: &mut Playlist) -> bool {
        let Some(c) = self.undo.pop_back() else {
            return false;
        };
        let inverse = c.apply(p);
        self.redo.push(inverse);
        true
    }

    /// Re-applies the last undone edit; `false` when there is nothing to redo.
    pub fn redo(&mut self, p: &mut Playlist) -> bool {
        let Some(c) = self.redo.pop() else {
            return false;
        };
        let inverse = c.apply(p);
        self.push_undo(inverse);
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Number of steps that can be undone.
    pub fn undo_steps(&self) -> usize {
        self.undo.len()
    }

    /// Number of steps that can be redone.
    pub fn redo_steps(&self) -> usize {
        self.redo.len()
    }

    /// Forgets all steps (after a change made outside the history).
    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    fn push_undo(&mut self, c: Change) {
        self.undo.push_back(c);
        while self.undo.len() > MAX_STEPS {
            self.undo.pop_front();
        }
    }
}

/// A change that can be applied to a playlist; applying it returns the change
/// that reverts it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Change {
    /// Insert `ids` at `at`.
    Insert { at: usize, ids: Vec<u32> },
    /// Remove the `len` items starting at `at`.
    RemoveRange { at: usize, len: usize },
    /// Insert items so that they end up at the given ascending indices.
    InsertAt { items: Vec<(usize, u32)> },
    /// Remove the items at these ascending indices.
    RemoveAt { idx: Vec<usize> },
    /// Replace the `len` items at `at` with `ids`.
    Splice {
        at: usize,
        len: usize,
        ids: Vec<u32>,
    },
}

impl Change {
    fn apply(self, p: &mut Playlist) -> Change {
        match self {
            Change::Insert { at, ids } => insert(p, at, ids),
            Change::RemoveRange { at, len } => remove_range(p, at, len),
            Change::InsertAt { items } => insert_at(p, items),
            Change::RemoveAt { idx } => remove_at(p, idx),
            Change::Splice { at, len, ids } => splice(p, at, len, ids),
        }
    }
}

/// The change that performs `e` on `items`; `None` when it changes nothing.
fn forward_of(e: Edit, items: &[u32]) -> Option<Change> {
    match e {
        Edit::Insert { at, ids } => (!ids.is_empty()).then_some(Change::Insert { at, ids }),
        Edit::Remove { removed } => {
            let mut idx: Vec<usize> = removed
                .into_iter()
                .map(|(i, _)| i)
                .filter(|&i| i < items.len())
                .collect();
            idx.sort_unstable();
            idx.dedup();
            (!idx.is_empty()).then_some(Change::RemoveAt { idx })
        }
        Edit::Replace { after, .. } => {
            let (at, cur_end, new_end) = diff_window(items, &after)?;
            Some(Change::Splice {
                at,
                len: cur_end - at,
                ids: after.get(at..new_end).unwrap_or_default().to_vec(),
            })
        }
    }
}

/// The change that reverts an applied `e`; `None` when it changed nothing.
fn inverse_of(e: Edit) -> Option<Change> {
    match e {
        Edit::Insert { at, ids } => {
            (!ids.is_empty()).then_some(Change::RemoveRange { at, len: ids.len() })
        }
        Edit::Remove { mut removed } => {
            removed.sort_by_key(|&(i, _)| i);
            removed.dedup_by_key(|&mut (i, _)| i);
            (!removed.is_empty()).then_some(Change::InsertAt { items: removed })
        }
        Edit::Replace { before, after } => {
            let (at, before_end, after_end) = diff_window(&before, &after)?;
            Some(Change::Splice {
                at,
                len: after_end - at,
                ids: before.get(at..before_end).unwrap_or_default().to_vec(),
            })
        }
    }
}

/// The differing window of `a` and `b` without their common prefix and
/// suffix: `(start, end in a, end in b)`; `None` when they are equal.
fn diff_window(a: &[u32], b: &[u32]) -> Option<(usize, usize, usize)> {
    if a == b {
        return None;
    }
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let max_suffix = a.len().min(b.len()) - prefix;
    let suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take(max_suffix)
        .take_while(|(x, y)| x == y)
        .count();
    Some((prefix, a.len() - suffix, b.len() - suffix))
}

fn clamp_index(i: Option<usize>, len: usize) -> Option<usize> {
    i.and_then(|i| len.checked_sub(1).map(|last| i.min(last)))
}

/// After a removal: nothing selected, focus on the row now at `at`.
fn focus_after_remove(p: &mut Playlist, at: Option<usize>) {
    p.clear_selection();
    p.focus = clamp_index(at, p.len());
    p.anchor = p.focus;
}

fn insert(p: &mut Playlist, at: usize, ids: Vec<u32>) -> Change {
    if ids.is_empty() {
        return Change::RemoveRange { at, len: 0 };
    }
    let at = p.insert(at, &ids);
    p.focus = Some(at);
    p.anchor = Some(at);
    Change::RemoveRange { at, len: ids.len() }
}

fn remove_range(p: &mut Playlist, at: usize, len: usize) -> Change {
    let n = p.len();
    // An insert recorded past the end was clamped to the end.
    let at = at.min(n.saturating_sub(len));
    let end = at.saturating_add(len).min(n);
    let ids = p.items.get(at..end).unwrap_or_default().to_vec();
    if !ids.is_empty() {
        let idx: Vec<usize> = (at..end).collect();
        p.remove_indices(&idx);
        focus_after_remove(p, Some(at));
    }
    Change::Insert { at, ids }
}

fn insert_at(p: &mut Playlist, items: Vec<(usize, u32)>) -> Change {
    if items.is_empty() {
        return Change::RemoveAt { idx: Vec::new() };
    }
    let total = p.len() + items.len();
    let mut out = Vec::with_capacity(total);
    let mut sel = Vec::with_capacity(total);
    let mut placed = Vec::with_capacity(items.len());
    let mut rest = p.items.iter().copied();
    for (idx, id) in items {
        while out.len() < idx {
            let Some(x) = rest.next() else {
                break;
            };
            out.push(x);
            sel.push(false);
        }
        placed.push(out.len());
        out.push(id);
        sel.push(true);
    }
    for x in rest {
        out.push(x);
        sel.push(false);
    }
    p.set_items(out);
    p.set_selection_flags(sel);
    p.focus = placed.first().copied();
    p.anchor = p.focus;
    Change::RemoveAt { idx: placed }
}

fn remove_at(p: &mut Playlist, mut idx: Vec<usize>) -> Change {
    let n = p.len();
    idx.retain(|&i| i < n);
    idx.sort_unstable();
    idx.dedup();
    let items: Vec<(usize, u32)> = idx
        .iter()
        .filter_map(|&i| p.items.get(i).map(|&id| (i, id)))
        .collect();
    if !items.is_empty() {
        p.remove_indices(&idx);
        focus_after_remove(p, idx.first().copied());
    }
    Change::InsertAt { items }
}

fn splice(p: &mut Playlist, at: usize, len: usize, ids: Vec<u32>) -> Change {
    let n = p.len();
    let at = at.min(n);
    let end = at.saturating_add(len).min(n);
    let old_focus = p.focus;
    let focus_id = old_focus.and_then(|f| p.items.get(f).copied());
    let flags = p.selection_flags();
    let flag = |i: usize| flags.get(i).copied().unwrap_or(false);
    let old = p.items.get(at..end).unwrap_or_default().to_vec();
    // How many times each id is selected inside the window.
    let mut selected: HashMap<u32, usize> = HashMap::new();
    for (k, &id) in old.iter().enumerate() {
        if flag(at + k) {
            *selected.entry(id).or_default() += 1;
        }
    }
    let total = n - old.len() + ids.len();
    let mut items = Vec::with_capacity(total);
    let mut sel = Vec::with_capacity(total);
    items.extend_from_slice(p.items.get(..at).unwrap_or_default());
    sel.extend((0..at).map(flag));
    for &id in &ids {
        let on = match selected.get_mut(&id) {
            Some(count) if *count > 0 => {
                *count -= 1;
                true
            }
            _ => false,
        };
        items.push(id);
        sel.push(on);
    }
    items.extend_from_slice(p.items.get(end..).unwrap_or_default());
    sel.extend((end..n).map(flag));
    p.set_items(items);
    p.set_selection_flags(sel);
    let focus = p.first_selected().or_else(|| match old_focus {
        Some(f) if f < at => Some(f),
        Some(f) if f >= end => Some(f - (end - at) + ids.len()),
        Some(_) => focus_id
            .and_then(|id| ids.iter().position(|&x| x == id))
            .map(|k| at + k)
            .or(Some(at)),
        None => None,
    });
    p.focus = clamp_index(focus, p.len());
    p.anchor = p.focus;
    Change::Splice {
        at,
        len: ids.len(),
        ids: old,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playlist(items: &[u32]) -> Playlist {
        Playlist::with_items("x", items.to_vec())
    }

    #[test]
    fn insert_undo_redo() {
        let mut p = playlist(&[10, 11, 12]);
        let mut h = History::new();
        assert!(!h.can_undo() && !h.can_redo());
        p.click(2);
        let at = p.insert(1, &[20, 21]);
        h.record(Edit::Insert {
            at,
            ids: vec![20, 21],
        });
        assert!(h.can_undo() && !h.can_redo());

        let rev = p.rev();
        assert!(h.undo(&mut p));
        assert_ne!(p.rev(), rev);
        assert!(p.dirty);
        assert_eq!(p.items, [10, 11, 12]);
        assert!(p.selected().is_empty());
        assert_eq!(p.focus, Some(1));
        assert_eq!(p.anchor, Some(1));
        assert!(!h.can_undo() && h.can_redo());

        let rev = p.rev();
        assert!(h.redo(&mut p));
        assert_ne!(p.rev(), rev);
        assert_eq!(p.items, [10, 20, 21, 11, 12]);
        assert_eq!(p.selected(), [1, 2]);
        assert_eq!(p.focus, Some(1));
        assert_eq!(p.anchor, Some(1));
        assert!(h.can_undo() && !h.can_redo());
    }

    #[test]
    fn undo_insert_at_end_focuses_last_row() {
        let mut p = playlist(&[1, 2]);
        let mut h = History::new();
        assert!(h.apply(
            &mut p,
            Edit::Insert {
                at: 99,
                ids: vec![3, 4]
            }
        ));
        assert_eq!(p.items, [1, 2, 3, 4]);
        assert_eq!(p.selected(), [2, 3]);
        assert_eq!(p.focus, Some(2));
        assert!(h.undo(&mut p));
        assert_eq!(p.items, [1, 2]);
        assert_eq!(p.focus, Some(1));
        // Undoing an insert into an empty playlist leaves no focus.
        let mut p = playlist(&[]);
        let mut h = History::new();
        assert!(h.apply(
            &mut p,
            Edit::Insert {
                at: 0,
                ids: vec![7]
            }
        ));
        assert!(h.undo(&mut p));
        assert!(p.is_empty());
        assert_eq!((p.focus, p.anchor), (None, None));
        // An insert recorded past the end (where `insert` clamped it) undoes too.
        let mut p = playlist(&[1, 2]);
        let mut h = History::new();
        p.insert(50, &[3]);
        h.record(Edit::Insert {
            at: 50,
            ids: vec![3],
        });
        assert!(h.undo(&mut p));
        assert_eq!(p.items, [1, 2]);
        assert!(h.redo(&mut p));
        assert_eq!(p.items, [1, 2, 3]);
    }

    #[test]
    fn remove_undo_redo() {
        let mut p = playlist(&[1, 2, 3, 4, 5, 6]);
        let mut h = History::new();
        let e = Edit::remove(&p.items, &[4, 1, 3, 4, 99]);
        assert_eq!(
            e,
            Edit::Remove {
                removed: vec![(1, 2), (3, 4), (4, 5)]
            }
        );
        p.remove_indices(&[1, 3, 4]);
        h.record(e);
        assert_eq!(p.items, [1, 3, 6]);

        let rev = p.rev();
        assert!(h.undo(&mut p));
        assert_ne!(p.rev(), rev);
        assert_eq!(p.items, [1, 2, 3, 4, 5, 6]);
        assert_eq!(p.selected(), [1, 3, 4]);
        assert_eq!(p.focus, Some(1));
        assert_eq!(p.anchor, Some(1));

        assert!(h.redo(&mut p));
        assert_eq!(p.items, [1, 3, 6]);
        assert!(p.selected().is_empty());
        assert_eq!(p.focus, Some(1));

        assert!(h.undo(&mut p));
        assert_eq!(p.items, [1, 2, 3, 4, 5, 6]);
        assert_eq!(p.selected(), [1, 3, 4]);
    }

    #[test]
    fn remove_through_apply_and_unsorted_record() {
        let mut p = playlist(&[1, 2, 3, 4]);
        let mut h = History::new();
        assert!(h.apply(
            &mut p,
            Edit::Remove {
                removed: vec![(3, 4), (0, 1), (3, 4), (9, 9)]
            }
        ));
        assert_eq!(p.items, [2, 3]);
        assert_eq!(p.focus, Some(0));
        assert!(h.undo(&mut p));
        assert_eq!(p.items, [1, 2, 3, 4]);
        assert_eq!(p.selected(), [0, 3]);
        assert_eq!(p.focus, Some(0));
        // A recorded remove in descending order is normalized too.
        let mut p = playlist(&[1, 2, 3, 4]);
        let mut h = History::new();
        p.remove_indices(&[0, 2]);
        h.record(Edit::Remove {
            removed: vec![(2, 3), (0, 1)],
        });
        assert!(h.undo(&mut p));
        assert_eq!(p.items, [1, 2, 3, 4]);
        assert_eq!(p.selected(), [0, 2]);
        assert!(h.redo(&mut p));
        assert_eq!(p.items, [2, 4]);
        // Removing the last rows focuses the new last row.
        let mut p = playlist(&[1, 2, 3]);
        let mut h = History::new();
        assert!(h.apply(&mut p, Edit::remove(&[1, 2, 3], &[1, 2])));
        assert_eq!(p.items, [1]);
        assert_eq!(p.focus, Some(0));
    }

    #[test]
    fn replace_keeps_selected_ids() {
        let mut p = playlist(&[5, 3, 9, 1]);
        let mut h = History::new();
        p.click(1);
        p.ctrl_click(3);
        assert_eq!(p.selected(), [1, 3]);
        let rev = p.rev();
        let before = p.items.clone();
        assert!(h.apply(
            &mut p,
            Edit::Replace {
                before,
                after: vec![1, 3, 5, 9],
            }
        ));
        assert_ne!(p.rev(), rev);
        assert_eq!(p.items, [1, 3, 5, 9]);
        assert_eq!(p.selected(), [0, 1]);
        assert_eq!(p.focus, Some(0));
        assert_eq!(p.anchor, Some(0));

        assert!(h.undo(&mut p));
        assert_eq!(p.items, [5, 3, 9, 1]);
        assert_eq!(p.selected(), [1, 3]);
        assert_eq!(p.focus, Some(1));

        assert!(h.redo(&mut p));
        assert_eq!(p.items, [1, 3, 5, 9]);
        assert_eq!(p.selected(), [0, 1]);
        assert_eq!(p.focus, Some(0));
    }

    #[test]
    fn replace_recorded_after_the_fact() {
        let mut p = playlist(&[4, 3, 2, 1]);
        let mut h = History::new();
        let before = p.items.clone();
        let after: Vec<u32> = before.iter().rev().copied().collect();
        p.set_items(after.clone());
        h.record(Edit::Replace { before, after });
        p.select_all();
        assert!(h.undo(&mut p));
        assert_eq!(p.items, [4, 3, 2, 1]);
        assert_eq!(p.selected(), [0, 1, 2, 3]);
        assert!(h.redo(&mut p));
        assert_eq!(p.items, [1, 2, 3, 4]);
    }

    #[test]
    fn replace_without_selection_follows_focused_track() {
        let mut p = playlist(&[5, 3, 9, 1]);
        let mut h = History::new();
        p.click(2);
        p.clear_selection();
        assert!(h.apply(
            &mut p,
            Edit::Replace {
                before: vec![],
                after: vec![1, 3, 5, 9],
            }
        ));
        assert!(p.selected().is_empty());
        assert_eq!(p.focus, Some(3));
        assert!(h.undo(&mut p));
        assert_eq!(p.focus, Some(2));
        // Focus outside the changed window keeps its row (shifted by length).
        let mut p = playlist(&[1, 2, 3, 4, 5]);
        let mut h = History::new();
        p.click(4);
        p.clear_selection();
        assert!(h.apply(
            &mut p,
            Edit::Replace {
                before: vec![],
                after: vec![2, 1, 3, 4, 5],
            }
        ));
        assert_eq!(p.focus, Some(4));
        assert_eq!(p.anchor, Some(4));
    }

    #[test]
    fn replace_with_repeated_ids_selects_as_many() {
        let mut p = playlist(&[7, 8, 7, 9]);
        let mut h = History::new();
        p.click(2);
        assert!(h.apply(
            &mut p,
            Edit::Replace {
                before: vec![],
                after: vec![9, 7, 8, 7],
            }
        ));
        assert_eq!(p.selected(), [1]);
        assert_eq!(p.focus, Some(1));
    }

    #[test]
    fn replace_stores_only_the_changed_window() {
        let items: Vec<u32> = (0..10_000).collect();
        let mut p = playlist(&items);
        let mut h = History::new();
        let mut after = items.clone();
        after.swap(5000, 5002);
        p.click(5000);
        assert!(h.apply(
            &mut p,
            Edit::Replace {
                before: items.clone(),
                after: after.clone(),
            }
        ));
        assert_eq!(
            h.undo.back(),
            Some(&Change::Splice {
                at: 5000,
                len: 3,
                ids: vec![5000, 5001, 5002]
            })
        );
        assert_eq!(p.items, after);
        assert_eq!(p.selected(), [5002]);
        assert!(h.undo(&mut p));
        assert_eq!(p.items, items);
        assert_eq!(p.selected(), [5000]);
        // A recorded insert keeps no ids on the undo stack.
        let mut h = History::new();
        h.record(Edit::Insert {
            at: 3,
            ids: vec![1; 1000],
        });
        assert_eq!(
            h.undo.back(),
            Some(&Change::RemoveRange { at: 3, len: 1000 })
        );
    }

    #[test]
    fn diff_windows() {
        assert_eq!(diff_window(&[1, 2, 3], &[1, 2, 3]), None);
        assert_eq!(diff_window(&[1, 2, 3], &[1, 9, 3]), Some((1, 2, 2)));
        assert_eq!(diff_window(&[1, 2, 3], &[3, 2, 1]), Some((0, 3, 3)));
        assert_eq!(diff_window(&[1, 1, 1], &[1, 1]), Some((2, 3, 2)));
        assert_eq!(diff_window(&[], &[1]), Some((0, 0, 1)));
        assert_eq!(diff_window(&[1, 2], &[1, 2, 1, 2]), Some((2, 2, 4)));
    }

    #[test]
    fn at_most_fifty_steps() {
        let mut p = playlist(&[]);
        let mut h = History::new();
        for i in 0..60 {
            let at = p.insert(p.len(), &[i]);
            h.record(Edit::Insert { at, ids: vec![i] });
        }
        assert_eq!(h.undo_steps(), MAX_STEPS);
        let mut undone = 0;
        while h.undo(&mut p) {
            undone += 1;
        }
        assert_eq!(undone, 50);
        assert_eq!(p.items, (0..10).collect::<Vec<u32>>());
        assert_eq!(h.redo_steps(), 50);
        let mut redone = 0;
        while h.redo(&mut p) {
            redone += 1;
        }
        assert_eq!(redone, 50);
        assert_eq!(p.items, (0..60).collect::<Vec<u32>>());
        assert_eq!((h.undo_steps(), h.redo_steps()), (50, 0));
    }

    #[test]
    fn record_clears_redo() {
        let mut p = playlist(&[1, 2, 3]);
        let mut h = History::new();
        assert!(h.apply(&mut p, Edit::remove(&[1, 2, 3], &[0])));
        let e = Edit::remove(&p.items, &[0]);
        assert!(h.apply(&mut p, e));
        assert!(h.undo(&mut p));
        assert!(h.can_redo());
        let at = p.insert(0, &[9]);
        h.record(Edit::Insert { at, ids: vec![9] });
        assert!(!h.can_redo());
        assert!(!h.redo(&mut p));
        assert_eq!(h.undo_steps(), 2);
        // `apply` clears it as well.
        assert!(h.undo(&mut p));
        assert!(h.can_redo());
        assert!(h.apply(
            &mut p,
            Edit::Insert {
                at: 0,
                ids: vec![8]
            }
        ));
        assert!(!h.can_redo());
    }

    #[test]
    fn no_op_edits_are_ignored() {
        let mut p = playlist(&[1, 2]);
        let mut h = History::new();
        assert!(h.apply(
            &mut p,
            Edit::Insert {
                at: 0,
                ids: vec![3]
            }
        ));
        assert!(h.undo(&mut p));
        h.record(Edit::Insert { at: 0, ids: vec![] });
        h.record(Edit::Remove { removed: vec![] });
        h.record(Edit::Replace {
            before: vec![1, 2],
            after: vec![1, 2],
        });
        let rev = p.rev();
        assert!(!h.apply(&mut p, Edit::remove(&[1, 2], &[5])));
        assert!(!h.apply(
            &mut p,
            Edit::Replace {
                before: vec![],
                after: vec![1, 2],
            }
        ));
        assert_eq!(p.rev(), rev);
        assert!(!h.can_undo());
        assert!(h.can_redo());
        assert!(!h.undo(&mut p));
    }

    #[test]
    fn clear_forgets_everything() {
        let mut p = playlist(&[1]);
        let mut h = History::new();
        assert!(h.apply(
            &mut p,
            Edit::Insert {
                at: 1,
                ids: vec![2]
            }
        ));
        assert!(h.apply(
            &mut p,
            Edit::Insert {
                at: 2,
                ids: vec![3]
            }
        ));
        assert!(h.undo(&mut p));
        h.clear();
        assert!(!h.can_undo() && !h.can_redo());
        assert_eq!(p.items, [1, 2]);
    }

    #[test]
    fn mismatched_playlist_does_not_panic() {
        let mut p = playlist(&[1, 2, 3, 4]);
        let mut h = History::new();
        assert!(h.apply(
            &mut p,
            Edit::Insert {
                at: 2,
                ids: vec![8, 9]
            }
        ));
        let e = Edit::remove(&p.items, &[0, 5]);
        assert!(h.apply(&mut p, e));
        assert!(h.apply(
            &mut p,
            Edit::Replace {
                before: vec![],
                after: vec![9, 8, 4, 3, 2],
            }
        ));
        p.set_items(Vec::new());
        while h.undo(&mut p) {}
        while h.redo(&mut p) {}
        p.set_items(vec![1]);
        while h.undo(&mut p) {}
        while h.redo(&mut p) {}
    }

    /// Tiny deterministic generator for the sequence test.
    struct Lcg(u64);

    impl Lcg {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) as usize) % n.max(1)
        }
    }

    #[test]
    fn random_sequences_undo_and_redo_exactly() {
        let mut rng = Lcg(42);
        for _ in 0..20 {
            let mut p = playlist(&(0..12).collect::<Vec<u32>>());
            let mut h = History::new();
            let mut states = vec![p.items.clone()];
            for step in 0..30u32 {
                let n = p.len();
                let e = match rng.below(4) {
                    0 => Edit::Insert {
                        at: rng.below(n + 1),
                        ids: (0..rng.below(3) + 1)
                            .map(|k| 100 + step * 10 + k as u32)
                            .collect(),
                    },
                    1 if n > 0 => {
                        let idx: Vec<usize> = (0..rng.below(3) + 1).map(|_| rng.below(n)).collect();
                        Edit::remove(&p.items, &idx)
                    }
                    2 if n > 1 => {
                        let mut after = p.items.clone();
                        after.swap(rng.below(n), rng.below(n));
                        Edit::Replace {
                            before: p.items.clone(),
                            after,
                        }
                    }
                    _ => Edit::Replace {
                        before: p.items.clone(),
                        after: p.items.iter().rev().copied().collect(),
                    },
                };
                if h.apply(&mut p, e) {
                    states.push(p.items.clone());
                }
            }
            for want in states.iter().rev().skip(1) {
                assert!(h.undo(&mut p));
                assert_eq!(&p.items, want);
            }
            assert!(!h.can_undo());
            for want in states.iter().skip(1) {
                assert!(h.redo(&mut p));
                assert_eq!(&p.items, want);
            }
            assert!(!h.can_redo());
        }
    }
}

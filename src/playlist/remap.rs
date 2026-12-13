//! Index maps for playlist edits (`map[old] = new`, `None` = removed): the playing
//! item, the queue and the engine's follow-up refer to items by index and follow
//! every insert, remove and reorder through these maps.

/// Map after removing the (any order) indices `removed` from a list of `len` items.
pub fn removal(len: usize, removed: &[usize]) -> Vec<Option<usize>> {
    let mut gone = vec![false; len];
    for &i in removed {
        if let Some(g) = gone.get_mut(i) {
            *g = true;
        }
    }
    let mut next = 0;
    gone.iter()
        .map(|&g| {
            if g {
                None
            } else {
                next += 1;
                Some(next - 1)
            }
        })
        .collect()
}

/// Map after inserting `count` items at `at`.
pub fn insertion(len: usize, at: usize, count: usize) -> Vec<Option<usize>> {
    (0..len)
        .map(|i| Some(if i < at { i } else { i + count }))
        .collect()
}

/// Map of a permutation: `perm[new] = old`.
pub fn permutation(perm: &[usize]) -> Vec<Option<usize>> {
    let mut map = vec![None; perm.len()];
    for (new, &old) in perm.iter().enumerate() {
        if let Some(m) = map.get_mut(old) {
            *m = Some(new);
        }
    }
    map
}

/// `perm[new] = old` for moving the selected rows (relative order kept) into the gap
/// before original row `to` (`0..=len`).
pub fn move_perm(len: usize, selected: &[usize], to: usize) -> Vec<usize> {
    let mut sel = vec![false; len];
    for &i in selected {
        if let Some(s) = sel.get_mut(i) {
            *s = true;
        }
    }
    let to = to.min(len);
    let before = (0..to).filter(|&i| !sel[i]);
    let moved = (0..len).filter(|&i| sel[i]);
    let after = (to..len).filter(|&i| !sel[i]);
    before.chain(moved).chain(after).collect()
}

/// Map between two versions of a list by item identity: the k-th occurrence of an
/// id in `before` maps to its k-th occurrence in `after` (undo / redo, where only
/// the two lists are known).
pub fn by_ids(before: &[u32], after: &[u32]) -> Vec<Option<usize>> {
    use std::collections::{HashMap, VecDeque};
    let mut at: HashMap<u32, VecDeque<usize>> = HashMap::with_capacity(after.len());
    for (i, id) in after.iter().enumerate() {
        at.entry(*id).or_default().push_back(i);
    }
    before
        .iter()
        .map(|id| at.get_mut(id).and_then(VecDeque::pop_front))
        .collect()
}

/// Applies `perm[new] = old` to `items`.
pub fn apply<T: Copy>(items: &[T], perm: &[usize]) -> Vec<T> {
    perm.iter().filter_map(|&i| items.get(i).copied()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_follow_edits() {
        assert_eq!(
            removal(5, &[3, 1]),
            vec![Some(0), None, Some(1), None, Some(2)]
        );
        assert_eq!(insertion(3, 1, 2), vec![Some(0), Some(3), Some(4)]);
        let perm = move_perm(6, &[1, 4], 3);
        assert_eq!(perm, vec![0, 2, 1, 4, 3, 5]);
        assert_eq!(
            apply(&[10, 11, 12, 13, 14, 15], &perm),
            vec![10, 12, 11, 14, 13, 15]
        );
        let map = permutation(&perm);
        assert_eq!(map[1], Some(2));
        assert_eq!(map[4], Some(3));
        assert_eq!(map[3], Some(4));
        // Moving to the end and to the start.
        assert_eq!(move_perm(4, &[0], 4), vec![1, 2, 3, 0]);
        assert_eq!(move_perm(4, &[2, 3], 0), vec![2, 3, 0, 1]);
        // Dropping inside the selection keeps the order.
        assert_eq!(move_perm(4, &[1, 2], 2), vec![0, 1, 2, 3]);
    }

    #[test]
    fn identity_maps_handle_duplicates() {
        // Undo of an insert of a duplicate at the front.
        assert_eq!(by_ids(&[7, 7, 8], &[7, 8]), vec![Some(0), None, Some(1)]);
        // A reorder.
        assert_eq!(
            by_ids(&[1, 2, 3], &[3, 1, 2]),
            vec![Some(1), Some(2), Some(0)]
        );
        // Undo of a removal (items come back).
        assert_eq!(by_ids(&[1, 3], &[1, 2, 3]), vec![Some(0), Some(2)]);
    }
}

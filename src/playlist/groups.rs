//! Group headers of the playlist view: consecutive items with the same group key
//! form a group; each group has a header row followed by its item rows.
//! Positions are computed arithmetically so 150,000-row playlists stay cheap.

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// Index of the first item of the group.
    pub first: u32,
    pub len: u32,
    /// Y of the header (or of the first item when headers are off).
    pub y: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Groups {
    pub spans: Vec<Span>,
    pub header_h: u32,
    pub row_h: u32,
    pub total_items: u32,
}

/// Row under a y position.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RowAt {
    Header(usize),
    Item(usize),
}

/// One visible row with its top y (content coordinates).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct VisibleRow {
    pub y: u64,
    pub kind: RowAt,
}

impl Groups {
    /// Builds groups from per-item keys (`None` = headers disabled → one span).
    pub fn build(keys: Option<&[u32]>, n: usize, header_h: u32, row_h: u32) -> Groups {
        let mut spans = Vec::new();
        let header = match keys {
            Some(_) => header_h,
            None => 0,
        };
        match keys {
            Some(k) if !k.is_empty() => {
                let mut y = 0u64;
                let mut start = 0usize;
                for i in 1..=k.len() {
                    let boundary = i == k.len() || k.get(i) != k.get(start);
                    if boundary {
                        let len = (i - start) as u32;
                        spans.push(Span {
                            first: start as u32,
                            len,
                            y,
                        });
                        y += header as u64 + len as u64 * row_h as u64;
                        start = i;
                    }
                }
            }
            _ => {
                if n > 0 {
                    spans.push(Span {
                        first: 0,
                        len: n as u32,
                        y: 0,
                    });
                }
            }
        }
        Groups {
            spans,
            header_h: header,
            row_h,
            total_items: n as u32,
        }
    }

    pub fn total_height(&self) -> u64 {
        match self.spans.last() {
            Some(s) => s.y + self.header_h as u64 + s.len as u64 * self.row_h as u64,
            None => 0,
        }
    }

    /// Span index that contains item `i`.
    pub fn group_of(&self, i: usize) -> Option<usize> {
        if i >= self.total_items as usize {
            return None;
        }
        let i = i as u32;
        let idx = self.spans.partition_point(|s| s.first <= i);
        idx.checked_sub(1)
    }

    /// Top y of item `i`.
    pub fn item_y(&self, i: usize) -> Option<u64> {
        let g = self.group_of(i)?;
        let s = self.spans.get(g)?;
        Some(s.y + self.header_h as u64 + (i as u64 - s.first as u64) * self.row_h as u64)
    }

    pub fn at(&self, y: u64) -> Option<RowAt> {
        let idx = self.spans.partition_point(|s| s.y <= y);
        let g = idx.checked_sub(1)?;
        let s = self.spans.get(g)?;
        let rel = y - s.y;
        if rel < self.header_h as u64 {
            return Some(RowAt::Header(g));
        }
        let k = (rel - self.header_h as u64) / self.row_h.max(1) as u64;
        if k < s.len as u64 {
            Some(RowAt::Item(s.first as usize + k as usize))
        } else {
            None
        }
    }

    /// Rows intersecting `[y0, y1)`.
    pub fn visible(&self, y0: u64, y1: u64) -> Vec<VisibleRow> {
        let mut out = Vec::new();
        let start = self.spans.partition_point(|s| s.y <= y0);
        let mut g = start.saturating_sub(1);
        let rh = self.row_h.max(1) as u64;
        while let Some(s) = self.spans.get(g) {
            if s.y >= y1 {
                break;
            }
            if self.header_h > 0 && s.y + self.header_h as u64 > y0 {
                out.push(VisibleRow {
                    y: s.y,
                    kind: RowAt::Header(g),
                });
            }
            let items_y = s.y + self.header_h as u64;
            let first_k = if y0 > items_y { (y0 - items_y) / rh } else { 0 };
            let mut k = first_k;
            while k < s.len as u64 {
                let y = items_y + k * rh;
                if y >= y1 {
                    break;
                }
                out.push(VisibleRow {
                    y,
                    kind: RowAt::Item(s.first as usize + k as usize),
                });
                k += 1;
            }
            g += 1;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_with_headers() {
        let keys = [1, 1, 1, 2, 2, 3];
        let g = Groups::build(Some(&keys), keys.len(), 22, 19);
        assert_eq!(g.spans.len(), 3);
        assert_eq!(g.item_y(0), Some(22));
        assert_eq!(g.item_y(3), Some(22 + 57 + 22));
        assert_eq!(g.total_height(), 3 * 22 + 6 * 19);
        assert_eq!(g.at(0), Some(RowAt::Header(0)));
        assert_eq!(g.at(22), Some(RowAt::Item(0)));
        assert_eq!(g.at(22 + 57), Some(RowAt::Header(1)));
        assert_eq!(g.at(10_000), None);
        let v = g.visible(30, 90);
        assert_eq!(v.first().map(|r| r.kind), Some(RowAt::Item(0)));
        assert!(v.iter().any(|r| r.kind == RowAt::Header(1)));
    }

    #[test]
    fn no_headers() {
        let g = Groups::build(None, 4, 22, 19);
        assert_eq!(g.item_y(2), Some(38));
        assert_eq!(g.at(38), Some(RowAt::Item(2)));
        assert_eq!(g.total_height(), 76);
        assert_eq!(g.visible(0, 1000).len(), 4);
    }

    #[test]
    fn empty() {
        let g = Groups::build(Some(&[]), 0, 22, 19);
        assert_eq!(g.total_height(), 0);
        assert!(g.visible(0, 100).is_empty());
        assert_eq!(g.at(0), None);
    }
}

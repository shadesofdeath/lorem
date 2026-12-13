//! User-defined playlist columns (Faz 19): a header name, a template in the
//! format language of [`super::titleformat`] and an alignment. They are kept in
//! `playlists.toml` next to the column layouts (README §15 "Saklama": the
//! columns are stored there); a layout refers to one by the key `custom:<id>`.

use super::titleformat::{FieldSource, Format};

/// Most user-defined columns kept.
pub const MAX_COLUMNS: usize = 32;
/// Longest name kept, in characters.
pub const NAME_MAX: usize = 64;
/// Longest template kept, in characters.
pub const TEMPLATE_MAX: usize = 1024;

/// How a user-defined column aligns its text.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum ColumnAlign {
    #[default]
    Left,
    Center,
    Right,
}

impl ColumnAlign {
    pub const ALL: [ColumnAlign; 3] = [ColumnAlign::Left, ColumnAlign::Center, ColumnAlign::Right];

    pub fn as_str(self) -> &'static str {
        match self {
            ColumnAlign::Left => "left",
            ColumnAlign::Center => "center",
            ColumnAlign::Right => "right",
        }
    }

    /// `left`, `center`, `right` (any case, surrounding spaces ignored).
    pub fn parse(s: &str) -> Option<ColumnAlign> {
        let s = s.trim();
        ColumnAlign::ALL
            .into_iter()
            .find(|a| a.as_str().eq_ignore_ascii_case(s))
    }
}

/// One user-defined column as it is saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomColumnDef {
    /// Stable id above 0; layouts refer to the column as `custom:<id>`.
    pub id: u32,
    /// Header text.
    pub name: String,
    pub template: String,
    pub align: ColumnAlign,
}

/// The layout key of column `id`.
pub fn key_of(id: u32) -> String {
    format!("custom:{id}")
}

/// `custom:<id>` → id (above 0).
pub fn id_of_key(key: &str) -> Option<u32> {
    let digits = key.strip_prefix("custom:")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().filter(|&n| n > 0)
}

/// `s` on one line (control characters become spaces), trimmed and cut to `max`
/// characters.
fn clip(s: &str, max: usize) -> String {
    let one_line: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let cut: String = one_line.trim().chars().take(max).collect();
    cut.trim_end().to_string()
}

/// `defs` as they can be used: ids above 0 and unique (a later duplicate goes),
/// names and templates on one line, trimmed, cut to [`NAME_MAX`] and
/// [`TEMPLATE_MAX`] characters and not empty; at most [`MAX_COLUMNS`] columns.
pub fn sanitize(defs: Vec<CustomColumnDef>) -> Vec<CustomColumnDef> {
    let mut out: Vec<CustomColumnDef> = Vec::new();
    for d in defs {
        if out.len() >= MAX_COLUMNS {
            break;
        }
        let name = clip(&d.name, NAME_MAX);
        let template = clip(&d.template, TEMPLATE_MAX);
        if d.id == 0 || name.is_empty() || template.is_empty() || out.iter().any(|o| o.id == d.id) {
            continue;
        }
        out.push(CustomColumnDef {
            id: d.id,
            name,
            template,
            align: d.align,
        });
    }
    out
}

/// A user-defined column with its compiled template.
#[derive(Clone, Debug, PartialEq)]
pub struct CustomColumn {
    pub def: CustomColumnDef,
    format: Format,
}

impl CustomColumn {
    pub fn new(def: CustomColumnDef) -> CustomColumn {
        let format = Format::parse(&def.template);
        CustomColumn { def, format }
    }

    /// The column's text for one track.
    pub fn text(&self, src: &dyn FieldSource) -> String {
        self.format.eval(src)
    }

    /// The fields the template reads (see [`Format::fields`]).
    pub fn fields(&self) -> Vec<String> {
        self.format.fields()
    }
}

/// The user-defined columns, in the order they were made.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CustomColumns {
    cols: Vec<CustomColumn>,
}

impl CustomColumns {
    /// The usable columns of `defs` (see [`sanitize`]).
    pub fn new(defs: &[CustomColumnDef]) -> CustomColumns {
        CustomColumns {
            cols: sanitize(defs.to_vec())
                .into_iter()
                .map(CustomColumn::new)
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.cols.is_empty()
    }

    pub fn len(&self) -> usize {
        self.cols.len()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, CustomColumn> {
        self.cols.iter()
    }

    /// The definitions, as they are saved.
    pub fn defs(&self) -> Vec<CustomColumnDef> {
        self.cols.iter().map(|c| c.def.clone()).collect()
    }

    pub fn get(&self, id: u32) -> Option<&CustomColumn> {
        self.cols.iter().find(|c| c.def.id == id)
    }

    /// An id no column has: one more than the largest.
    pub fn next_id(&self) -> u32 {
        self.cols
            .iter()
            .map(|c| c.def.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }

    /// Whether another column can be added.
    pub fn is_full(&self) -> bool {
        self.cols.len() >= MAX_COLUMNS
    }

    /// Replaces the column with the id of `def`, or adds it at the end. `false`
    /// (and nothing changes) when `def` is not usable (see [`sanitize`]) or a new
    /// column does not fit.
    pub fn upsert(&mut self, def: CustomColumnDef) -> bool {
        let Some(def) = sanitize(vec![def]).pop() else {
            return false;
        };
        if let Some(c) = self.cols.iter_mut().find(|c| c.def.id == def.id) {
            *c = CustomColumn::new(def);
            return true;
        }
        if self.is_full() {
            return false;
        }
        self.cols.push(CustomColumn::new(def));
        true
    }

    /// Removes column `id`; `false` when there is none.
    pub fn remove(&mut self, id: u32) -> bool {
        let before = self.cols.len();
        self.cols.retain(|c| c.def.id != id);
        self.cols.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn def(id: u32, name: &str, template: &str) -> CustomColumnDef {
        CustomColumnDef {
            id,
            name: name.into(),
            template: template.into(),
            align: ColumnAlign::Left,
        }
    }

    struct Src(HashMap<&'static str, &'static str>);

    impl FieldSource for Src {
        fn field(&self, name: &str) -> Option<String> {
            self.0.get(name).map(|s| s.to_string())
        }
    }

    #[test]
    fn keys_round_trip() {
        assert_eq!(key_of(7), "custom:7");
        assert_eq!(id_of_key("custom:7"), Some(7));
        assert_eq!(id_of_key("custom:0"), None);
        assert_eq!(id_of_key("custom:"), None);
        assert_eq!(id_of_key("custom:+3"), None);
        assert_eq!(id_of_key("custom:x"), None);
        assert_eq!(id_of_key("title"), None);
        assert_eq!(id_of_key("custom:99999999999"), None);
    }

    #[test]
    fn alignments_parse() {
        for a in ColumnAlign::ALL {
            assert_eq!(ColumnAlign::parse(a.as_str()), Some(a));
        }
        assert_eq!(ColumnAlign::parse(" RIGHT "), Some(ColumnAlign::Right));
        assert_eq!(ColumnAlign::parse("middle"), None);
        assert_eq!(ColumnAlign::default(), ColumnAlign::Left);
    }

    #[test]
    fn sanitize_drops_unusable_columns() {
        let long_name = "n".repeat(NAME_MAX + 10);
        let defs = vec![
            def(0, "Zero", "{title}"),
            def(1, "  Year ", " {date:year} "),
            def(1, "Duplicate", "{title}"),
            def(2, "", "{title}"),
            def(3, "Empty", "   "),
            def(4, &long_name, "a\nb\tc"),
        ];
        let out = sanitize(defs);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], def(1, "Year", "{date:year}"));
        assert_eq!(out[1].name.chars().count(), NAME_MAX);
        assert_eq!(out[1].template, "a b c");
        let many: Vec<CustomColumnDef> = (1..=MAX_COLUMNS as u32 + 5)
            .map(|i| def(i, "c", "x"))
            .collect();
        assert_eq!(sanitize(many).len(), MAX_COLUMNS);
    }

    #[test]
    fn columns_evaluate_their_templates() {
        let cols = CustomColumns::new(&[def(3, "Year", "{date:year}[ · {genre}]")]);
        let src = Src(HashMap::from([("date", "2019-05-04"), ("genre", "Indie")]));
        let c = cols.get(3).expect("column 3");
        assert_eq!(c.text(&src), "2019 · Indie");
        assert_eq!(c.fields(), ["date", "genre"]);
        assert!(cols.get(4).is_none());
    }

    #[test]
    fn upsert_and_remove() {
        let mut cols = CustomColumns::default();
        assert!(cols.is_empty());
        assert_eq!(cols.next_id(), 1);
        assert!(cols.upsert(def(1, "A", "{artist}")));
        assert!(cols.upsert(def(5, "B", "{album}")));
        assert_eq!(cols.next_id(), 6);
        assert!(cols.upsert(def(1, "A2", "{artist:upper}")));
        assert_eq!(cols.len(), 2);
        assert_eq!(cols.get(1).map(|c| c.def.name.as_str()), Some("A2"));
        assert!(!cols.upsert(def(2, " ", "{x}")));
        assert!(cols.remove(1));
        assert!(!cols.remove(1));
        assert_eq!(cols.defs(), vec![def(5, "B", "{album}")]);
        let mut full = CustomColumns::new(
            &(1..=MAX_COLUMNS as u32)
                .map(|i| def(i, "c", "x"))
                .collect::<Vec<_>>(),
        );
        assert!(full.is_full());
        assert!(!full.upsert(def(999, "new", "x")));
        assert!(full.upsert(def(3, "edited", "x")));
    }
}

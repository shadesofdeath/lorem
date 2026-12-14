//! Tag editing for the Properties window (§11): the fields of the selected files
//! as Name/Value rows, edits that keep `«multiple values»`, and the Tools (Auto
//! track number, Format from file name, Capitalize). Pure logic: the window draws
//! a [`TagModel`] and the tag writer applies its [`TagModel::edits`].

use crate::i18n::{self, Lang};
use crate::t;
use crate::tags::fields::{self, Fields, STANDARD};
use crate::tags::filename::Pattern;
use crate::tags::write::Edit;
use crate::ui::widgets::props::{self, MULTIPLE};

/// Fields whose values must be whole numbers.
const NUMBERS: [&str; 4] = ["Track number", "Total tracks", "Disc number", "Total discs"];
/// Fields Capitalize changes when no row is selected.
const CAPITALIZE: [&str; 6] = [
    "Artist",
    "Title",
    "Album",
    "Genre",
    "Album artist",
    "Composer",
];

/// Display name of a file-name pattern field (`tags::filename`).
pub fn pattern_field_name(field: &str) -> &'static str {
    match field {
        "artist" => "Artist",
        "title" => "Title",
        "album" => "Album",
        "tracknumber" => "Track number",
        "date" => "Date",
        "genre" => "Genre",
        "album artist" => "Album artist",
        "discnumber" => "Disc number",
        _ => "",
    }
}

/// One file of the selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagFile {
    pub path: String,
    pub writable: bool,
    /// Faz 47: the file cannot be tagged and its edits go to the library as
    /// external tags of this subsong (it counts as writable then).
    pub external: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Change {
    None,
    /// The same values for every file (empty = remove the field).
    All(Vec<String>),
    /// Values per file, in file order.
    PerFile(Vec<Vec<String>>),
    /// Removed from every file (a custom field's row disappears).
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    name: String,
    /// Saved values per file (empty = the file has no such field).
    orig: Vec<Vec<String>>,
    change: Change,
}

impl Row {
    fn standard(&self) -> bool {
        STANDARD.contains(&self.name.as_str())
    }

    fn current(&self, i: usize) -> &[String] {
        match &self.change {
            Change::None => self.orig.get(i).map(Vec::as_slice).unwrap_or(&[]),
            Change::All(v) => v,
            Change::PerFile(v) => v.get(i).map(Vec::as_slice).unwrap_or(&[]),
            Change::Removed => &[],
        }
    }

    fn visible(&self) -> bool {
        self.standard() || self.change != Change::Removed
    }

    /// Drops a change that leaves every file as it was.
    fn normalize(&mut self) {
        if self.change == Change::None {
            return;
        }
        let n = self.orig.len();
        if (0..n).all(|i| self.current(i) == self.orig[i].as_slice()) {
            let removed_custom = self.change == Change::Removed && !self.standard();
            // A removed custom field nobody had stays hidden.
            if !removed_custom {
                self.change = Change::None;
            }
        }
    }
}

/// What a visible row shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowView {
    pub name: String,
    pub text: String,
    /// The files have different values (`«multiple values»`).
    pub multiple: bool,
    /// Edited and not applied yet.
    pub changed: bool,
}

/// The fields of the selected files, with the edits made so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TagModel {
    pub files: Vec<TagFile>,
    rows: Vec<Row>,
}

impl TagModel {
    /// Rows for the files' fields: the standard fields first (always listed),
    /// then every other field of any file, by name.
    pub fn new(files: Vec<(String, Fields)>) -> TagModel {
        let n = files.len();
        let mut rows: Vec<Row> = STANDARD
            .iter()
            .map(|s| Row {
                name: (*s).to_string(),
                orig: vec![Vec::new(); n],
                change: Change::None,
            })
            .collect();
        let mut extra: Vec<Row> = Vec::new();
        for (i, (_, f)) in files.iter().enumerate() {
            for field in &f.fields {
                let row = match rows.iter_mut().find(|r| r.name == field.name) {
                    Some(r) => r,
                    None => match extra.iter().position(|r| r.name == field.name) {
                        Some(k) => &mut extra[k],
                        None => {
                            extra.push(Row {
                                name: field.name.clone(),
                                orig: vec![Vec::new(); n],
                                change: Change::None,
                            });
                            let k = extra.len() - 1;
                            &mut extra[k]
                        }
                    },
                };
                row.orig[i].extend(field.values.iter().cloned());
            }
        }
        extra.sort_by_key(|r| r.name.to_lowercase());
        rows.extend(extra);
        TagModel {
            files: files
                .into_iter()
                .map(|(path, f)| TagFile {
                    path,
                    writable: f.writable,
                    external: None,
                })
                .collect(),
            rows,
        }
    }

    /// At least one file can be written (otherwise the fields are grey).
    pub fn writable(&self) -> bool {
        self.files.iter().any(|f| f.writable)
    }

    fn visible_index(&self, row: usize) -> Option<usize> {
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.visible())
            .nth(row)
            .map(|(i, _)| i)
    }

    fn row_named(&self, name: &str) -> Option<usize> {
        self.rows.iter().position(|r| r.name == name)
    }

    /// The visible rows.
    pub fn rows(&self) -> Vec<RowView> {
        self.rows
            .iter()
            .filter(|r| r.visible())
            .map(|r| {
                let n = self.files.len();
                let first = r.current(0);
                let multiple = (1..n).any(|i| r.current(i) != first);
                RowView {
                    name: r.name.clone(),
                    text: if multiple {
                        MULTIPLE.to_string()
                    } else {
                        fields::join(first)
                    },
                    multiple,
                    changed: r.change != Change::None,
                }
            })
            .collect()
    }

    pub fn row_count(&self) -> usize {
        self.rows.iter().filter(|r| r.visible()).count()
    }

    /// Text an editor starts with for a visible row.
    pub fn edit_text(&self, row: usize) -> String {
        self.rows()
            .get(row)
            .map(|r| r.text.clone())
            .unwrap_or_default()
    }

    /// Sets a visible row from edited text (one value for every file). The
    /// unchanged `«multiple values»` text keeps each file's values.
    pub fn set_text(&mut self, row: usize, text: &str) -> Result<(), String> {
        let Some(i) = self.visible_index(row) else {
            return Ok(());
        };
        let multiple = self.rows().get(row).is_some_and(|r| r.multiple);
        if multiple && text.trim() == MULTIPLE {
            return Ok(());
        }
        let name = self.rows[i].name.clone();
        let values = fields::split(&name, text);
        check_numbers(&name, &values)?;
        let r = &mut self.rows[i];
        r.change = Change::All(values);
        r.normalize();
        Ok(())
    }

    /// Adds a field (or finds the one with that name); returns its visible row.
    pub fn add_field(&mut self, name: &str) -> Result<usize, String> {
        let name = fields::canonical_name(name).ok_or_else(|| t!("tagedit.invalid_field_name"))?;
        let i = match self.row_named(&name) {
            Some(i) => {
                if self.rows[i].change == Change::Removed {
                    self.rows[i].change = Change::None;
                }
                i
            }
            None => {
                self.rows.push(Row {
                    name,
                    orig: vec![Vec::new(); self.files.len()],
                    change: Change::None,
                });
                self.rows.len() - 1
            }
        };
        Ok(self.rows[..i].iter().filter(|r| r.visible()).count())
    }

    /// Removes a visible row's field from every file (a standard field stays
    /// listed, empty).
    pub fn remove_field(&mut self, row: usize) {
        let Some(i) = self.visible_index(row) else {
            return;
        };
        let r = &mut self.rows[i];
        if !r.standard() && r.orig.iter().all(Vec::is_empty) {
            // Added in this window and never saved: just drop it.
            self.rows.remove(i);
            return;
        }
        r.change = Change::Removed;
        r.normalize();
    }

    /// Whether a visible row can be removed (custom fields, or standard ones
    /// that have a value).
    pub fn can_remove(&self, row: usize) -> bool {
        self.visible_index(row).is_some_and(|i| {
            let r = &self.rows[i];
            !r.standard() || (0..self.files.len()).any(|k| !r.current(k).is_empty())
        })
    }

    fn set_per_file(&mut self, name: &str, values: Vec<Vec<String>>) {
        let i = match self.row_named(name) {
            Some(i) => i,
            None => {
                self.rows.push(Row {
                    name: name.to_string(),
                    orig: vec![Vec::new(); self.files.len()],
                    change: Change::None,
                });
                self.rows.len() - 1
            }
        };
        let r = &mut self.rows[i];
        let first = values.first().cloned().unwrap_or_default();
        r.change = if values.iter().all(|v| *v == first) {
            Change::All(first)
        } else {
            Change::PerFile(values)
        };
        r.normalize();
    }

    /// Tools › Auto track number: 1..N in selection (playlist) order, Total
    /// tracks = N.
    pub fn auto_track_number(&mut self) {
        let n = self.files.len();
        let numbers = (1..=n).map(|i| vec![i.to_string()]).collect();
        self.set_per_file("Track number", numbers);
        self.set_per_file("Total tracks", vec![vec![n.to_string()]; n]);
    }

    /// Tools › Format from file name: the pattern's fields for every file whose
    /// name fits it; returns how many did.
    pub fn format_from_file_name(&mut self, pattern: &Pattern) -> usize {
        let mut matched = 0;
        let mut per_field: Vec<(String, Vec<Vec<String>>)> = Vec::new();
        for (i, f) in self.files.iter().enumerate() {
            let Some(pairs) = pattern.apply(&f.path) else {
                continue;
            };
            matched += 1;
            for (field, value) in pairs {
                let name = pattern_field_name(&field);
                if name.is_empty() {
                    continue;
                }
                let k = match per_field.iter().position(|(n, _)| n == name) {
                    Some(k) => k,
                    None => {
                        let cur = self.current_values(name);
                        per_field.push((name.to_string(), cur));
                        per_field.len() - 1
                    }
                };
                per_field[k].1[i] = fields::split(name, &value);
            }
        }
        for (name, values) in per_field {
            self.set_per_file(&name, values);
        }
        matched
    }

    fn current_values(&self, name: &str) -> Vec<Vec<String>> {
        let n = self.files.len();
        match self.row_named(name) {
            Some(i) => (0..n).map(|k| self.rows[i].current(k).to_vec()).collect(),
            None => vec![Vec::new(); n],
        }
    }

    /// Tools › Capitalize: Title Case for the selected row, or for the name and
    /// title fields when no row is selected.
    pub fn capitalize(&mut self, row: Option<usize>) {
        let names: Vec<String> = match row.and_then(|r| self.visible_index(r)) {
            Some(i) => vec![self.rows[i].name.clone()],
            None => CAPITALIZE.iter().map(|s| (*s).to_string()).collect(),
        };
        for name in names {
            if NUMBERS.contains(&name.as_str()) || name == "Date" {
                continue;
            }
            let cur = self.current_values(&name);
            let new: Vec<Vec<String>> = cur
                .iter()
                .map(|vals| vals.iter().map(|v| title_case(v)).collect())
                .collect();
            if new != cur {
                self.set_per_file(&name, new);
            }
        }
    }

    /// Unapplied edits exist.
    pub fn is_dirty(&self) -> bool {
        !self.edits().is_empty() || !self.external_edits().is_empty()
    }

    /// File `i`'s edits go to the library (Faz 47).
    pub fn set_external(&mut self, i: usize, subsong: u32) {
        if let Some(f) = self.files.get_mut(i) {
            f.writable = true;
            f.external = Some(subsong);
        }
    }

    /// Files whose edits the library keeps (Faz 47).
    pub fn external_count(&self) -> usize {
        self.files.iter().filter(|f| f.external.is_some()).count()
    }

    /// The tag edits for every writable file that changes, in file order
    /// (not the files whose edits the library keeps: [`Self::external_edits`]).
    pub fn edits(&self) -> Vec<(String, Vec<Edit>)> {
        (0..self.files.len())
            .filter(|&i| self.files[i].writable && self.files[i].external.is_none())
            .filter_map(|i| {
                let e = self.file_edits(i);
                (!e.is_empty()).then(|| (self.files[i].path.clone(), e))
            })
            .collect()
    }

    /// The edits of the files whose tags the library keeps (Faz 47), as
    /// (path, subsong, edits).
    pub fn external_edits(&self) -> Vec<(String, u32, Vec<Edit>)> {
        self.files
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                let subsong = f.external?;
                let e = self.file_edits(i);
                (!e.is_empty()).then(|| (f.path.clone(), subsong, e))
            })
            .collect()
    }

    fn file_edits(&self, i: usize) -> Vec<Edit> {
        let mut edits = Vec::new();
        for r in &self.rows {
            if r.change == Change::None {
                continue;
            }
            let cur = r.current(i);
            let orig = r.orig.get(i).map(Vec::as_slice).unwrap_or(&[]);
            if cur == orig {
                continue;
            }
            edits.push(if cur.is_empty() {
                Edit::Remove {
                    name: r.name.clone(),
                }
            } else {
                Edit::Set {
                    name: r.name.clone(),
                    values: cur.to_vec(),
                }
            });
        }
        edits
    }

    /// Apply: the edits were handed to the writer, so they are the saved state
    /// now (read-only files keep their values).
    pub fn mark_applied(&mut self) {
        let writable: Vec<bool> = self.files.iter().map(|f| f.writable).collect();
        for r in &mut self.rows {
            if r.change == Change::None {
                continue;
            }
            for (i, w) in writable.iter().enumerate() {
                if *w {
                    let cur = r.current(i).to_vec();
                    r.orig[i] = cur;
                }
            }
            r.change = Change::None;
            r.normalize();
        }
        self.rows
            .retain(|r| r.standard() || r.orig.iter().any(|v| !v.is_empty()));
    }
}

fn check_numbers(name: &str, values: &[String]) -> Result<(), String> {
    if NUMBERS.contains(&name)
        && values
            .iter()
            .any(|v| v.is_empty() || !v.chars().all(|c| c.is_ascii_digit()))
    {
        return Err(t!(
            "tagedit.must_be_number",
            name = props::field_label(name)
        ));
    }
    Ok(())
}

/// The standard fields a track's library information knows (files that are not
/// read: CUE regions, unreadable files, the demo fixture); read-only.
pub fn fields_from_info(t: &crate::library::track::TrackInfo) -> Fields {
    let num = |n: u32| {
        if n == 0 {
            Vec::new()
        } else {
            vec![n.to_string()]
        }
    };
    let text = |name: &str, s: &str| fields::split(name, s);
    let values: [(&str, Vec<String>); 11] = [
        ("Artist", text("Artist", &t.artist)),
        ("Title", text("Title", &t.title)),
        ("Album", text("Album", &t.album)),
        ("Date", text("Date", &t.date)),
        ("Genre", text("Genre", &t.genre)),
        ("Track number", num(t.track_no)),
        ("Total tracks", num(t.track_total)),
        ("Album artist", text("Album artist", &t.album_artist)),
        ("Disc number", num(t.disc_no)),
        ("Total discs", num(t.disc_total)),
        ("Comment", text("Comment", &t.comment)),
    ];
    Fields {
        fields: values
            .into_iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(name, values)| fields::Field {
                name: name.to_string(),
                values,
            })
            .collect(),
        writable: false,
    }
}

/// Auto track number outside the Properties window: 1..N in the given
/// (playlist) order, Total tracks = N.
pub fn auto_number_edits(paths: &[String]) -> Vec<(String, Vec<Edit>)> {
    let n = paths.len();
    paths
        .iter()
        .enumerate()
        .map(|(i, p)| {
            (
                p.clone(),
                vec![
                    Edit::Set {
                        name: "Track number".into(),
                        values: vec![(i + 1).to_string()],
                    },
                    Edit::Set {
                        name: "Total tracks".into(),
                        values: vec![n.to_string()],
                    },
                ],
            )
        })
        .collect()
}

/// The fields `pattern` finds in a file name: (display name, value) pairs, or
/// `None` when the name does not fit.
pub fn fields_from_name(path: &str, pattern: &Pattern) -> Option<Vec<(&'static str, String)>> {
    let pairs = pattern.apply(path)?;
    Some(
        pairs
            .into_iter()
            .map(|(f, v)| (pattern_field_name(&f), v))
            .filter(|(n, _)| !n.is_empty())
            .collect(),
    )
}

/// Format from file name outside the Properties window: edits for the files
/// whose name fits the pattern.
pub fn file_name_edits(paths: &[String], pattern: &Pattern) -> Vec<(String, Vec<Edit>)> {
    paths
        .iter()
        .filter_map(|p| {
            let pairs = fields_from_name(p, pattern)?;
            let edits: Vec<Edit> = pairs
                .into_iter()
                .map(|(name, v)| {
                    let values = fields::split(name, &v);
                    if values.is_empty() {
                        Edit::Remove {
                            name: name.to_string(),
                        }
                    } else {
                        Edit::Set {
                            name: name.to_string(),
                            values,
                        }
                    }
                })
                .collect();
            (!edits.is_empty()).then(|| (p.clone(), edits))
        })
        .collect()
}

/// Title Case with English rules (§11): every word starts with a capital except
/// a, an, the, of, in, on, and, or, to inside the text. Text in one case is
/// rewritten word by word; in mixed-case text the rest of each word is kept
/// (McCartney, AC/DC). The capitals follow the interface language (§18: `i` →
/// `İ` in Turkish), through [`crate::util::text::title_case`].
pub fn title_case(s: &str) -> String {
    title_case_in(i18n::lang(), s)
}

/// [`title_case`] with the case rules of `lang`.
pub fn title_case_in(lang: Lang, s: &str) -> String {
    let one_case = !s.chars().any(char::is_lowercase) || !s.chars().any(char::is_uppercase);
    if one_case {
        crate::util::text::title_case_in(lang, &lower_words(lang, s))
    } else {
        crate::util::text::title_case_in(lang, s)
    }
}

/// Words Title Case keeps in lower case inside the text (English, as in
/// `util::text`).
const SMALL_WORDS: [&str; 9] = ["a", "an", "the", "of", "in", "on", "and", "or", "to"];

/// `s` in lower case with the rules of `lang`, except that the English small
/// words keep the English rules ("IN" → "in", not "ın" in Turkish), so Title
/// Case still recognizes them.
fn lower_words(lang: Lang, s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        let en = word.to_lowercase();
        if SMALL_WORDS.contains(&en.as_str()) {
            out.push_str(&en);
        } else {
            out.push_str(&i18n::to_lower_in(lang, word));
        }
        word.clear();
    };
    for c in s.chars() {
        if c.is_alphanumeric() {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.extend(c.to_lowercase());
        }
    }
    flush(&mut word, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tags::fields::Field;

    fn file(path: &str, fields: &[(&str, &[&str])], writable: bool) -> (String, Fields) {
        (
            path.to_string(),
            Fields {
                fields: fields
                    .iter()
                    .map(|(n, v)| Field {
                        name: (*n).to_string(),
                        values: v.iter().map(|s| (*s).to_string()).collect(),
                    })
                    .collect(),
                writable,
            },
        )
    }

    fn row(m: &TagModel, name: &str) -> Option<(usize, RowView)> {
        m.rows()
            .into_iter()
            .enumerate()
            .find(|(_, r)| r.name == name)
    }

    fn two() -> TagModel {
        TagModel::new(vec![
            file(
                "C:\\M\\01 - One.flac",
                &[
                    ("Artist", &["Mara Lind"]),
                    ("Title", &["One"]),
                    ("MOOD", &["calm"]),
                ],
                true,
            ),
            file(
                "C:\\M\\02 - Two.flac",
                &[
                    ("Artist", &["Mara Lind"]),
                    ("Title", &["Two"]),
                    ("LABEL", &["North"]),
                ],
                true,
            ),
        ])
    }

    #[test]
    fn rows_list_standard_fields_then_others() {
        let m = two();
        let names: Vec<String> = m.rows().into_iter().map(|r| r.name).collect();
        assert_eq!(&names[..STANDARD.len()], STANDARD);
        assert_eq!(&names[STANDARD.len()..], ["LABEL", "MOOD"]);
        let (_, artist) = row(&m, "Artist").unwrap();
        assert_eq!(artist.text, "Mara Lind");
        assert!(!artist.multiple);
        let (_, title) = row(&m, "Title").unwrap();
        assert_eq!(title.text, MULTIPLE);
        assert!(title.multiple);
        // A field only one file has differs from the other's "missing".
        assert!(row(&m, "MOOD").unwrap().1.multiple);
        assert!(!m.is_dirty());
    }

    #[test]
    fn edits_keep_multiple_values_and_write_changes_to_all() {
        let mut m = two();
        let (ti, _) = row(&m, "Title").unwrap();
        // The untouched «multiple values» text keeps each file's title.
        m.set_text(ti, MULTIPLE).unwrap();
        assert!(!m.is_dirty());
        let (ai, _) = row(&m, "Album").unwrap();
        m.set_text(ai, "Northern Static").unwrap();
        let (gi, _) = row(&m, "Genre").unwrap();
        m.set_text(gi, "Ambient; Electronic").unwrap();
        let e = m.edits();
        assert_eq!(e.len(), 2);
        for (_, edits) in &e {
            assert_eq!(
                edits,
                &vec![
                    Edit::Set {
                        name: "Album".into(),
                        values: vec!["Northern Static".into()]
                    },
                    Edit::Set {
                        name: "Genre".into(),
                        values: vec!["Ambient".into(), "Electronic".into()]
                    },
                ]
            );
        }
        assert!(row(&m, "Album").unwrap().1.changed);
        // Setting the saved value again is no change.
        m.set_text(ai, "").unwrap();
        m.set_text(gi, "").unwrap();
        assert!(!m.is_dirty());
        // One title for both files.
        m.set_text(ti, "Same").unwrap();
        assert_eq!(m.edits().len(), 2);
        assert_eq!(row(&m, "Title").unwrap().1.text, "Same");
    }

    #[test]
    fn numbers_are_checked() {
        let mut m = two();
        let (i, _) = row(&m, "Track number").unwrap();
        assert_eq!(
            m.set_text(i, "3a"),
            Err("Track number must be a number".to_string())
        );
        assert!(m.set_text(i, "3").is_ok());
        assert!(m.set_text(i, "").is_ok());
    }

    #[test]
    fn add_and_remove_fields() {
        let mut m = two();
        let i = m.add_field("mood").unwrap();
        assert_eq!(m.rows()[i].name, "MOOD");
        let i = m.add_field("albumartist").unwrap();
        assert_eq!(m.rows()[i].name, "Album artist");
        assert!(m.add_field(" ").is_err());
        let i = m.add_field("Catalog").unwrap();
        assert_eq!(m.rows()[i].name, "CATALOG");
        assert!(!m.is_dirty(), "an empty new field writes nothing");
        m.set_text(i, "LR-001").unwrap();
        assert_eq!(m.edits().len(), 2);
        // Removing a field added here drops its row.
        m.remove_field(i);
        assert!(row(&m, "CATALOG").is_none());
        assert!(!m.is_dirty());
        // Removing a saved custom field hides it and removes it where present.
        let (li, _) = row(&m, "LABEL").unwrap();
        assert!(m.can_remove(li));
        m.remove_field(li);
        assert!(row(&m, "LABEL").is_none());
        let e = m.edits();
        assert_eq!(
            e,
            vec![(
                "C:\\M\\02 - Two.flac".to_string(),
                vec![Edit::Remove {
                    name: "LABEL".into()
                }]
            )]
        );
        // Adding it back restores it.
        let li = m.add_field("label").unwrap();
        assert_eq!(m.rows()[li].text, MULTIPLE);
        assert!(!m.is_dirty());
        // A standard field stays listed, emptied.
        let (ai, _) = row(&m, "Artist").unwrap();
        m.remove_field(ai);
        assert_eq!(row(&m, "Artist").unwrap().1.text, "");
        let (ci, _) = row(&m, "Comment").unwrap();
        assert!(!m.can_remove(ci), "nothing to remove");
    }

    #[test]
    fn apply_makes_edits_the_saved_state() {
        let mut m = two();
        let (ai, _) = row(&m, "Album").unwrap();
        m.set_text(ai, "X").unwrap();
        let (li, _) = row(&m, "LABEL").unwrap();
        m.remove_field(li);
        m.mark_applied();
        assert!(!m.is_dirty());
        assert_eq!(row(&m, "Album").unwrap().1.text, "X");
        assert!(!row(&m, "Album").unwrap().1.changed);
        assert!(row(&m, "LABEL").is_none());
        // Setting the old value is a change again.
        let (ai, _) = row(&m, "Album").unwrap();
        m.set_text(ai, "").unwrap();
        assert!(m.is_dirty());
    }

    #[test]
    fn read_only_files_get_no_edits() {
        let mut m = TagModel::new(vec![
            file("C:\\a.flac", &[("Title", &["A"])], true),
            file("C:\\b.dsf", &[("Title", &["B"])], false),
        ]);
        assert!(m.writable());
        let (ti, _) = row(&m, "Title").unwrap();
        m.set_text(ti, "Z").unwrap();
        assert_eq!(m.edits().len(), 1);
        m.mark_applied();
        // The read-only file kept its title.
        assert_eq!(row(&m, "Title").unwrap().1.text, MULTIPLE);
        let ro = TagModel::new(vec![file("C:\\b.dsf", &[], false)]);
        assert!(!ro.writable());
    }

    #[test]
    fn auto_track_number_follows_the_selection_order() {
        let mut m = TagModel::new(vec![
            file("C:\\c.flac", &[("Track number", &["7"])], true),
            file("C:\\a.flac", &[], true),
            file("C:\\b.flac", &[], true),
        ]);
        m.auto_track_number();
        let e = m.edits();
        let tracks: Vec<(String, Vec<Edit>)> = e;
        assert_eq!(tracks.len(), 3);
        assert_eq!(
            tracks[0].1,
            vec![
                Edit::Set {
                    name: "Track number".into(),
                    values: vec!["1".into()]
                },
                Edit::Set {
                    name: "Total tracks".into(),
                    values: vec!["3".into()]
                },
            ]
        );
        assert_eq!(
            tracks[2].1[0],
            Edit::Set {
                name: "Track number".into(),
                values: vec!["3".into()]
            }
        );
        assert_eq!(row(&m, "Track number").unwrap().1.text, MULTIPLE);
        assert_eq!(row(&m, "Total tracks").unwrap().1.text, "3");
        let direct = auto_number_edits(&["C:\\x.flac".into(), "C:\\y.flac".into()]);
        assert_eq!(direct.len(), 2);
        assert_eq!(
            direct[1].1[0],
            Edit::Set {
                name: "Track number".into(),
                values: vec!["2".into()]
            }
        );
    }

    #[test]
    fn format_from_file_name_sets_matching_files() {
        let mut m = TagModel::new(vec![
            file("C:\\M\\03 - Paper Boats.flac", &[("Title", &["x"])], true),
            file("C:\\M\\bonus.flac", &[("Title", &["Bonus"])], true),
        ]);
        let p = crate::tags::filename::parse_pattern("%tracknumber% - %title%").unwrap();
        assert_eq!(m.format_from_file_name(&p), 1);
        let e = m.edits();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].0, "C:\\M\\03 - Paper Boats.flac");
        assert!(e[0].1.contains(&Edit::Set {
            name: "Title".into(),
            values: vec!["Paper Boats".into()]
        }));
        assert!(e[0].1.contains(&Edit::Set {
            name: "Track number".into(),
            values: vec!["03".into()]
        }));
        let direct = file_name_edits(
            &[
                "C:\\M\\03 - Paper Boats.flac".into(),
                "C:\\M\\x.flac".into(),
            ],
            &p,
        );
        assert_eq!(direct.len(), 1);
        let p = crate::tags::filename::parse_pattern("%artist%\\%album%\\%_% %title%").unwrap();
        let f = fields_from_name("D:\\Music\\Mara Lind\\Northern\\01 Glass.flac", &p).unwrap();
        assert_eq!(
            f,
            vec![
                ("Artist", "Mara Lind".to_string()),
                ("Album", "Northern".to_string()),
                ("Title", "Glass".to_string())
            ]
        );
    }

    #[test]
    fn capitalize_uses_title_case() {
        assert_eq!(title_case("the sound of silence"), "The Sound of Silence");
        assert_eq!(title_case("A TALE OF TWO CITIES"), "A Tale of Two Cities");
        assert_eq!(
            title_case("songs to learn and sing"),
            "Songs to Learn and Sing"
        );
        assert_eq!(
            title_case("what are you waiting for"),
            "What Are You Waiting For"
        );
        assert_eq!(
            title_case("something to hold on to"),
            "Something to Hold on To"
        );
        assert_eq!(
            title_case("Paul McCartney and wings"),
            "Paul McCartney and Wings"
        );
        assert_eq!(
            title_case("back in black by AC/DC"),
            "Back in Black By AC/DC"
        );
        assert_eq!(title_case("(live in tokyo)"), "(Live in Tokyo)");
        assert_eq!(title_case("  two  spaces "), "  Two  Spaces ");
        assert_eq!(title_case(""), "");
        let mut m = TagModel::new(vec![file(
            "C:\\a.flac",
            &[
                ("Title", &["the end of the world"]),
                ("Artist", &["mara lind"]),
                ("Comment", &["keep me"]),
            ],
            true,
        )]);
        let (ci, _) = row(&m, "Comment").unwrap();
        m.capitalize(Some(ci));
        assert_eq!(row(&m, "Comment").unwrap().1.text, "Keep Me");
        let mut m2 = m.clone();
        m2.capitalize(None);
        assert_eq!(row(&m2, "Title").unwrap().1.text, "The End of the World");
        assert_eq!(row(&m2, "Artist").unwrap().1.text, "Mara Lind");
        // Number fields are left alone.
        let (ti, _) = row(&m, "Track number").unwrap();
        m.capitalize(Some(ti));
        assert_eq!(m.edits()[0].1.len(), 1);
    }

    #[test]
    fn title_case_follows_the_interface_language() {
        // Turkish capitals (§18): i → İ, ı → I, also in one-case text.
        assert_eq!(title_case_in(Lang::Tr, "istanbul ılık"), "İstanbul Ilık");
        assert_eq!(title_case_in(Lang::Tr, "İSTANBUL ILIK"), "İstanbul Ilık");
        assert_eq!(
            title_case_in(Lang::Tr, "istanbul'da bir gece"),
            "İstanbul'da Bir Gece"
        );
        // The English small words stay small in Turkish too.
        assert_eq!(title_case_in(Lang::Tr, "BACK IN BLACK"), "Back in Black");
        assert_eq!(
            title_case_in(Lang::Tr, "Paul McCartney and wings"),
            "Paul McCartney and Wings"
        );
        // English rules in English.
        assert_eq!(title_case_in(Lang::En, "istanbul ılık"), "Istanbul Ilık");
        assert_eq!(title_case_in(Lang::En, "BACK IN BLACK"), "Back in Black");
    }

    #[test]
    fn errors_in_turkish() {
        let tr = |key: &'static str| i18n::text_in(Lang::Tr, key);
        assert_eq!(
            i18n::format(tr("tagedit.must_be_number"), &[("name", &"Parça no")]),
            "Parça no bir sayı olmalı"
        );
        assert_eq!(tr("tagedit.invalid_field_name"), "Geçersiz alan adı");
        // English (the interface language of the tests) is unchanged.
        let mut m = TagModel::new(vec![file("C:\\a.flac", &[], true)]);
        assert_eq!(m.add_field(" "), Err("Invalid field name".to_string()));
        let (i, _) = row(&m, "Disc number").unwrap();
        assert_eq!(
            m.set_text(i, "x"),
            Err("Disc number must be a number".to_string())
        );
    }
}

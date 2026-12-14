//! Quick tag presets (Faz 45): `[[tagging.quick]]` entries that write one tag
//! field — or the library rating — for the selected tracks with one click
//! (Edit › Quick tags, the row and library tree menus, `tags.quick.N`
//! shortcuts).
//!
//! Pure functions: [`target`] reads a preset, [`plan`] turns it and the
//! tracks' current values into tag edits (the tag writer thread reads the
//! files for it), [`plan_rating`] gives the rating to set. The edits go
//! through the controller's tag writing path like every other tag edit.

use crate::config::settings::{QuickMode, QuickTag};
use crate::tags::fields;
use crate::tags::write::Edit;

/// The `field` of a preset that sets the library rating.
pub const RATING: &str = "Rating";

/// What a preset writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// The library rating (1–5; 0 clears).
    Rating(u8),
    /// A tag field (its canonical name, as [`fields::canonical_name`] gives
    /// it) and the values.
    Field { name: String, values: Vec<String> },
}

/// A preset as the tag writer applies it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickOp {
    /// The canonical field name.
    pub field: String,
    pub values: Vec<String>,
    pub mode: QuickMode,
}

/// The preset's target; `None` when its field is no tag field (an empty or
/// hidden name such as `LYRICS`) or a rating is not 0–5.
pub fn target(p: &QuickTag) -> Option<Target> {
    let field = p.field.trim();
    if field.eq_ignore_ascii_case(RATING) {
        let v = p.value.trim();
        let r = if v.is_empty() || p.mode == QuickMode::Clear {
            0
        } else {
            v.parse::<u8>().ok().filter(|r| *r <= 5)?
        };
        return Some(Target::Rating(r));
    }
    let name = fields::canonical_name(field)?;
    let values = fields::split(&name, &p.value);
    Some(Target::Field { name, values })
}

/// The tag writer's operation for a preset whose target is a field.
pub fn op(p: &QuickTag) -> Option<QuickOp> {
    match target(p)? {
        Target::Field { name, values } => Some(QuickOp {
            field: name,
            values,
            mode: p.mode,
        }),
        Target::Rating(_) => None,
    }
}

/// The preset's menu label: its name (trimmed), else `Field: value`.
pub fn label(p: &QuickTag) -> String {
    let name = p.name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    match p.value.trim() {
        "" => p.field.trim().to_string(),
        v => format!("{}: {v}", p.field.trim()),
    }
}

fn same(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

fn has_all(current: &[String], values: &[String]) -> bool {
    !values.is_empty() && values.iter().all(|v| current.iter().any(|c| same(c, v)))
}

/// The edit for each file (in order) that applies `op` to its `current`
/// values of the field; `None` leaves the file as it is.
///
/// * `set`: the values replace the field (no values: the field goes);
/// * `add`: a multi-value field gets the values it lacks, a single-value one
///   is replaced;
/// * `toggle`: when every file has every value, the values are removed (a
///   single-value field goes); otherwise each file lacking them gets them as
///   with `add`;
/// * `clear`: the field goes.
pub fn plan(op: &QuickOp, current: &[Vec<String>]) -> Vec<Option<Edit>> {
    let multi = fields::is_multi(&op.field);
    let remove_all = op.mode == QuickMode::Toggle
        && !current.is_empty()
        && current.iter().all(|c| has_all(c, &op.values));
    current
        .iter()
        .map(|cur| {
            let new: Vec<String> = match op.mode {
                QuickMode::Clear => Vec::new(),
                QuickMode::Set => op.values.clone(),
                QuickMode::Toggle if remove_all => {
                    if multi {
                        cur.iter()
                            .filter(|c| !op.values.iter().any(|v| same(c, v)))
                            .cloned()
                            .collect()
                    } else {
                        Vec::new()
                    }
                }
                QuickMode::Add | QuickMode::Toggle => {
                    if multi {
                        let mut out = cur.clone();
                        for v in &op.values {
                            if !out.iter().any(|c| same(c, v)) {
                                out.push(v.clone());
                            }
                        }
                        out
                    } else {
                        op.values.clone()
                    }
                }
            };
            if new == *cur {
                return None;
            }
            Some(if new.is_empty() {
                Edit::Remove {
                    name: op.field.clone(),
                }
            } else {
                Edit::Set {
                    name: op.field.clone(),
                    values: new,
                }
            })
        })
        .collect()
}

/// The rating a rating preset gives the tracks rated `current`: `toggle`
/// clears it when every track has it already.
pub fn plan_rating(mode: QuickMode, rating: u8, current: &[u8]) -> u8 {
    match mode {
        QuickMode::Clear => 0,
        QuickMode::Toggle if !current.is_empty() && current.iter().all(|&r| r == rating) => 0,
        _ => rating,
    }
}

/// The values of `field` (canonical) in a file's fields.
pub fn values_in(f: &fields::Fields, field: &str) -> Vec<String> {
    f.fields
        .iter()
        .filter(|x| x.name == field)
        .flat_map(|x| x.values.iter().cloned())
        .collect()
}

/// Demo presets (snapshots): a mood, a genre added, a rating, a mood cleared.
pub fn demo() -> Vec<QuickTag> {
    let p = |name: &str, field: &str, value: &str, mode| QuickTag {
        name: name.into(),
        field: field.into(),
        value: value.into(),
        mode,
    };
    vec![
        p("Mood: Calm", "Mood", "Calm", QuickMode::Toggle),
        p("Genre: Jazz", "Genre", "Jazz", QuickMode::Add),
        p("Rating: 5", "Rating", "5", QuickMode::Set),
        p("Clear mood", "Mood", "", QuickMode::Clear),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(field: &str, values: &[&str], mode: QuickMode) -> QuickOp {
        QuickOp {
            field: fields::canonical_name(field).expect("field"),
            values: values.iter().map(|v| v.to_string()).collect(),
            mode,
        }
    }

    fn v(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

    fn set(field: &str, values: &[&str]) -> Option<Edit> {
        Some(Edit::Set {
            name: fields::canonical_name(field).expect("field"),
            values: v(values),
        })
    }

    fn remove(field: &str) -> Option<Edit> {
        Some(Edit::Remove {
            name: fields::canonical_name(field).expect("field"),
        })
    }

    #[test]
    fn presets_name_a_field_or_the_rating() {
        let p = |field: &str, value: &str, mode| QuickTag {
            name: String::new(),
            field: field.into(),
            value: value.into(),
            mode,
        };
        assert_eq!(
            target(&p("Mood", "Calm", QuickMode::Set)),
            Some(Target::Field {
                name: "MOOD".into(),
                values: v(&["Calm"])
            })
        );
        assert_eq!(
            target(&p("genre", "Jazz; Soul", QuickMode::Add)),
            Some(Target::Field {
                name: "Genre".into(),
                values: v(&["Jazz", "Soul"])
            })
        );
        assert_eq!(
            target(&p("rating", "5", QuickMode::Set)),
            Some(Target::Rating(5))
        );
        assert_eq!(
            target(&p("Rating", "", QuickMode::Set)),
            Some(Target::Rating(0))
        );
        assert_eq!(
            target(&p("Rating", "4", QuickMode::Clear)),
            Some(Target::Rating(0))
        );
        assert_eq!(target(&p("Rating", "6", QuickMode::Set)), None);
        assert_eq!(target(&p("Lyrics", "x", QuickMode::Set)), None);
        assert_eq!(target(&p("  ", "x", QuickMode::Set)), None);
        assert_eq!(label(&p("Mood", "Calm", QuickMode::Set)), "Mood: Calm");
        assert_eq!(label(&p("Mood", "", QuickMode::Clear)), "Mood");
        assert_eq!(label(&demo()[3]), "Clear mood");
    }

    #[test]
    fn set_replaces_and_clear_removes() {
        let o = op("Genre", &["Jazz"], QuickMode::Set);
        let cur = [v(&["Rock", "Pop"]), v(&["Jazz"]), v(&[])];
        assert_eq!(
            plan(&o, &cur),
            vec![set("Genre", &["Jazz"]), None, set("Genre", &["Jazz"])]
        );
        let o = op("Mood", &[], QuickMode::Clear);
        assert_eq!(
            plan(&o, &[v(&["Calm"]), v(&[])]),
            vec![remove("Mood"), None]
        );
        // Set without a value removes the field too.
        let o = op("Comment", &[], QuickMode::Set);
        assert_eq!(plan(&o, &[v(&["x"])]), vec![remove("Comment")]);
    }

    #[test]
    fn add_appends_to_multi_value_fields_only() {
        let o = op("Genre", &["Jazz"], QuickMode::Add);
        assert_eq!(
            plan(&o, &[v(&["Soul"]), v(&["jazz"]), v(&[])]),
            vec![
                set("Genre", &["Soul", "Jazz"]),
                None,
                set("Genre", &["Jazz"])
            ]
        );
        // Title holds one value: add replaces it.
        let o = op("Title", &["Intro"], QuickMode::Add);
        assert_eq!(plan(&o, &[v(&["Old"])]), vec![set("Title", &["Intro"])]);
    }

    #[test]
    fn toggle_removes_only_when_every_track_has_the_value() {
        let o = op("Mood", &["Calm"], QuickMode::Toggle);
        // Not all have it: those without get it, the others stay.
        assert_eq!(
            plan(&o, &[v(&["Calm"]), v(&["Dark"])]),
            vec![None, set("Mood", &["Dark", "Calm"])]
        );
        // All have it: it goes, other values stay.
        assert_eq!(
            plan(&o, &[v(&["Calm"]), v(&["Dark", "calm"])]),
            vec![remove("Mood"), set("Mood", &["Dark"])]
        );
        // A single-value field is cleared or set.
        let o = op("Comment", &["Live"], QuickMode::Toggle);
        assert_eq!(plan(&o, &[v(&["Live"])]), vec![remove("Comment")]);
        assert_eq!(
            plan(&o, &[v(&["Live"]), v(&["Studio"])]),
            vec![None, set("Comment", &["Live"])]
        );
        assert_eq!(plan(&o, &[]), Vec::<Option<Edit>>::new());
    }

    #[test]
    fn rating_presets() {
        assert_eq!(plan_rating(QuickMode::Set, 5, &[0, 5]), 5);
        assert_eq!(plan_rating(QuickMode::Toggle, 5, &[5, 5]), 0);
        assert_eq!(plan_rating(QuickMode::Toggle, 5, &[5, 3]), 5);
        assert_eq!(plan_rating(QuickMode::Clear, 5, &[5]), 0);
        assert_eq!(plan_rating(QuickMode::Add, 4, &[1]), 4);
    }
}

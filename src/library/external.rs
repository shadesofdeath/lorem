//! External tags (Faz 47): tag values Lorem keeps in the library for tracks
//! whose files cannot take them — formats without a tag writer, read-only
//! files, folders or media, and CUE sheet tracks (regions of an image whose
//! metadata comes from the sheet).
//!
//! An [`Overlay`] maps a field (its canonical name, as
//! [`fields::canonical_name`] gives it) to values; a field without values is
//! cleared. It lies over the file's tags wherever the track is shown: the
//! library database stores tracks with it applied (columns, title formats,
//! the query language, grouping, the filter panel and the tree all see it,
//! and every rescan applies it again), the window's track store applies it
//! to every track it takes in, and the Properties window shows it. Keys are
//! the path (separators normalised, case ignored as Windows does) and the
//! subsong, so a CUE track has its own.

use crate::library::track::TrackInfo;
use crate::tags::fields::{self, Field, Fields};
use crate::tags::write::Edit;
use std::collections::{BTreeMap, HashMap};

/// Field → values; no values: the field is cleared.
pub type Overlay = BTreeMap<String, Vec<String>>;

/// The overlay of one track: (path, subsong, overlay).
pub type Entry = (String, u32, Overlay);

/// Separator of the values of a field as the database keeps them.
const SEP: char = '\u{1F}';

/// The key of a track's external tags: its path with `\` separators, in
/// lower case, then `#subsong`.
pub fn key(path: &str, subsong: u32) -> String {
    format!(
        "{}#{subsong}",
        crate::library::db::normalize_path(path).to_lowercase()
    )
}

/// The values of a field as one database text (`""`: cleared).
pub fn encode(values: &[String]) -> String {
    let mut out = String::new();
    for (i, v) in values.iter().enumerate() {
        if i > 0 {
            out.push(SEP);
        }
        out.push_str(v);
    }
    out
}

/// The values of a database text.
pub fn decode(text: &str) -> Vec<String> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split(SEP).map(str::to_string).collect()
    }
}

/// What tag edits change, as an overlay: `Set` gives values, `Remove`
/// clears. Edits of pictures, lyrics, ReplayGain and statistics are not
/// kept (see [`keeps`]).
pub fn from_edits(edits: &[Edit]) -> Overlay {
    let mut o = Overlay::new();
    for e in edits {
        match e {
            Edit::Set { name, values } => {
                if let Some(n) = fields::canonical_name(name) {
                    let values: Vec<String> = values
                        .iter()
                        .map(|v| v.trim().to_string())
                        .filter(|v| !v.is_empty())
                        .collect();
                    o.insert(n, values);
                }
            }
            Edit::Remove { name } => {
                if let Some(n) = fields::canonical_name(name) {
                    o.insert(n, Vec::new());
                }
            }
            _ => {}
        }
    }
    o
}

/// Whether an edit can be kept as external tags (text fields only).
pub fn keeps(e: &Edit) -> bool {
    matches!(e, Edit::Set { .. } | Edit::Remove { .. })
}

/// Edits that write an overlay into a file (Export external tags).
pub fn to_edits(o: &Overlay) -> Vec<Edit> {
    o.iter()
        .map(|(name, values)| {
            if values.is_empty() {
                Edit::Remove { name: name.clone() }
            } else {
                Edit::Set {
                    name: name.clone(),
                    values: values.clone(),
                }
            }
        })
        .collect()
}

/// `base` with the fields of `change` replacing its own.
pub fn merged(base: Option<&Overlay>, change: &Overlay) -> Overlay {
    let mut out = base.cloned().unwrap_or_default();
    for (k, v) in change {
        out.insert(k.clone(), v.clone());
    }
    out
}

fn number(values: &[String]) -> u32 {
    values
        .first()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(0)
}

/// Puts an overlay on a track's fields. Fields a [`TrackInfo`] has no place
/// for (custom ones such as `MOOD`) are only seen in Properties
/// ([`apply_fields`]), as with the file's own tags.
pub fn apply(t: &mut TrackInfo, o: &Overlay) {
    for (name, values) in o {
        let text = fields::join(values);
        match name.as_str() {
            "Artist" => t.artist = text,
            "Title" => t.title = text,
            "Album" => t.album = text,
            "Date" => t.date = text,
            "Genre" => t.genre = text,
            "Album artist" => t.album_artist = text,
            "Composer" => t.composer = text,
            "Comment" => t.comment = text,
            "Track number" => t.track_no = number(values),
            "Total tracks" => t.track_total = number(values),
            "Disc number" => t.disc_no = number(values),
            "Total discs" => t.disc_total = number(values),
            _ => {}
        }
    }
}

/// Puts an overlay on the fields the Properties window edits.
pub fn apply_fields(f: &mut Fields, o: &Overlay) {
    for (name, values) in o {
        let at = f.fields.iter().position(|x| x.name == *name);
        match (at, values.is_empty()) {
            (Some(i), true) => {
                f.fields.remove(i);
            }
            (Some(i), false) => f.fields[i].values = values.clone(),
            (None, false) => f.fields.push(Field {
                name: name.clone(),
                values: values.clone(),
            }),
            (None, true) => {}
        }
    }
}

/// The external tags the window knows, by [`key`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExternalTags {
    map: HashMap<String, Overlay>,
}

impl ExternalTags {
    pub fn from_entries(entries: Vec<Entry>) -> ExternalTags {
        let mut e = ExternalTags::default();
        for (path, subsong, o) in entries {
            e.set(&path, subsong, o);
        }
        e
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn get(&self, path: &str, subsong: u32) -> Option<&Overlay> {
        if self.map.is_empty() {
            return None;
        }
        self.map.get(&key(path, subsong))
    }

    /// Keeps `o` for the track (an empty overlay removes its entry).
    pub fn set(&mut self, path: &str, subsong: u32, o: Overlay) {
        if o.is_empty() {
            self.map.remove(&key(path, subsong));
        } else {
            self.map.insert(key(path, subsong), o);
        }
    }

    pub fn remove(&mut self, path: &str, subsong: u32) -> Option<Overlay> {
        self.map.remove(&key(path, subsong))
    }

    /// A file moved or was renamed: the entries of every subsong follow.
    /// Returns how many moved.
    pub fn rename(&mut self, old: &str, new: &str) -> usize {
        let from = key(old, 0);
        let Some((old_base, _)) = from.rsplit_once('#') else {
            return 0;
        };
        let moved: Vec<String> = self
            .map
            .keys()
            .filter(|k| k.rsplit_once('#').is_some_and(|(p, _)| p == old_base))
            .cloned()
            .collect();
        for k in &moved {
            let Some(o) = self.map.remove(k) else {
                continue;
            };
            let subsong = k
                .rsplit_once('#')
                .and_then(|(_, s)| s.parse::<u32>().ok())
                .unwrap_or(0);
            self.map.insert(key(new, subsong), o);
        }
        moved.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(pairs: &[(&str, &[&str])]) -> Overlay {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.iter().map(|s| s.to_string()).collect()))
            .collect()
    }

    #[test]
    fn keys_ignore_case_and_separators() {
        assert_eq!(key("C:/Music/A.flac", 0), key("c:\\music\\a.FLAC", 0));
        assert_ne!(key("C:\\a.flac", 0), key("C:\\a.flac", 2));
        assert_eq!(key("C:\\Müzik\\a.flac", 1), key("c:\\MÜZIK\\A.flac", 1));
    }

    #[test]
    fn edits_become_an_overlay_and_back() {
        let edits = vec![
            Edit::Set {
                name: "genre".into(),
                values: vec!["Jazz".into(), " ".into(), "Soul".into()],
            },
            Edit::Remove {
                name: "Mood".into(),
            },
            Edit::Cover { data: vec![1, 2] },
        ];
        let ov = from_edits(&edits);
        assert_eq!(ov, o(&[("Genre", &["Jazz", "Soul"]), ("MOOD", &[])]));
        assert!(!keeps(&edits[2]) && keeps(&edits[0]));
        let back = to_edits(&ov);
        assert_eq!(back.len(), 2);
        assert!(matches!(&back[1], Edit::Remove { name } if name == "MOOD"));
        let m = merged(Some(&o(&[("Genre", &["Rock"]), ("Title", &["A"])])), &ov);
        assert_eq!(m["Genre"], ["Jazz", "Soul"]);
        assert_eq!(m["Title"], ["A"]);
        assert_eq!(decode(&encode(&m["Genre"])), m["Genre"]);
        assert_eq!(decode(""), Vec::<String>::new());
    }

    #[test]
    fn an_overlay_lies_over_the_track_and_the_fields() {
        let mut t = TrackInfo {
            title: "File title".into(),
            genre: "Rock".into(),
            track_no: 4,
            comment: "keep".into(),
            ..Default::default()
        };
        let ov = o(&[
            ("Title", &["Library title"]),
            ("Genre", &["Jazz", "Soul"]),
            ("Track number", &["7"]),
            ("Comment", &[]),
            ("MOOD", &["Calm"]),
        ]);
        apply(&mut t, &ov);
        assert_eq!(t.title, "Library title");
        assert_eq!(t.genre, "Jazz; Soul");
        assert_eq!(t.track_no, 7);
        assert_eq!(t.comment, "");
        let mut f = Fields {
            fields: vec![
                Field {
                    name: "Comment".into(),
                    values: vec!["keep".into()],
                },
                Field {
                    name: "Title".into(),
                    values: vec!["File title".into()],
                },
            ],
            writable: false,
        };
        apply_fields(&mut f, &ov);
        let names: Vec<&str> = f.fields.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, ["Title", "Genre", "MOOD", "Track number"]);
        assert_eq!(f.fields[0].values, ["Library title"]);
        assert!(f
            .fields
            .iter()
            .any(|x| x.name == "MOOD" && x.values == ["Calm"]));
    }

    #[test]
    fn the_map_follows_renames_of_every_subsong() {
        let mut e = ExternalTags::default();
        e.set("C:\\a.flac", 0, o(&[("Title", &["A"])]));
        e.set("C:\\a.flac", 3, o(&[("Title", &["Three"])]));
        e.set("C:\\b.flac", 0, o(&[("Title", &["B"])]));
        assert_eq!(e.len(), 3);
        assert_eq!(e.rename("c:/A.FLAC", "D:\\x\\a.flac"), 2);
        assert!(e.get("C:\\a.flac", 0).is_none());
        assert_eq!(
            e.get("d:\\X\\a.flac", 3).map(|o| o["Title"].clone()),
            Some(vec!["Three".into()])
        );
        assert!(e.get("C:\\b.flac", 0).is_some());
        e.set("C:\\b.flac", 0, Overlay::new());
        assert_eq!(e.len(), 2);
        assert!(e.remove("D:\\x\\a.flac", 0).is_some());
        let again =
            ExternalTags::from_entries(vec![("C:\\c.flac".into(), 1, o(&[("Album", &["C"])]))]);
        assert!(again.get("c:\\C.flac", 1).is_some());
    }
}

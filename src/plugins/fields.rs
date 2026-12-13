//! Track fields for argument expansion and plugin messages, and the expansion
//! of argument templates with the format engine
//! ([`crate::playlist::titleformat`]: `%field%`, `[optional blocks]`).

use std::collections::BTreeMap;

use serde::Serialize;

use super::event::{value_text, Event};
use crate::library::track::TrackInfo;
use crate::playlist::titleformat::{FieldSource, Format};

/// The canonical names [`TrackInfo::field`] knows, in its order.
const TRACK_NAMES: [&str; 20] = [
    "title",
    "artist",
    "album artist",
    "album",
    "date",
    "genre",
    "comment",
    "tracknumber",
    "totaltracks",
    "discnumber",
    "totaldiscs",
    "codec",
    "bitrate",
    "samplerate",
    "channels",
    "length",
    "filename",
    "path",
    "rating",
    "playcount",
];

/// Other spellings [`TrackInfo::field`] accepts, and the canonical name each
/// stands for.
const ALIASES: [(&str, &str); 5] = [
    ("albumartist", "album artist"),
    ("year", "date"),
    ("track", "tracknumber"),
    ("disc", "discnumber"),
    ("duration", "length"),
];

/// The canonical spelling of a field name: trimmed, lowercase, aliases
/// resolved (`Year` → `date`).
fn canonical(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    match ALIASES.iter().find(|(alias, _)| *alias == lower) {
        Some((_, target)) => (*target).to_string(),
        None => lower,
    }
}

/// Field values of one track, by format-field name: lowercase, as in
/// `%album artist%` (`title`, `artist`, `album artist`, `album`, `date`,
/// `genre`, `tracknumber`, `path`, `rating`, …). Names are stored in their
/// canonical spelling, so `year`, `track`, `disc`, `duration` and
/// `albumartist` find `date`, `tracknumber`, `discnumber`, `length` and
/// `album artist`. A missing field expands to nothing.
///
/// Serializes as a JSON object of strings with sorted keys (the `"track"`
/// object of plugin messages).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct TrackFields(BTreeMap<String, String>);

impl TrackFields {
    pub fn new() -> TrackFields {
        TrackFields::default()
    }

    /// Sets a field (name trimmed, lowercased, aliases resolved). A value that
    /// is empty or only whitespace removes the field, as the format engine
    /// treats such values as missing anyway.
    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        let name = canonical(name);
        if name.is_empty() {
            return;
        }
        let value = value.into();
        if value.trim().is_empty() {
            self.0.remove(&name);
        } else {
            self.0.insert(name, value);
        }
    }

    /// [`TrackFields::set`] for building in one expression.
    pub fn with(mut self, name: &str, value: impl Into<String>) -> TrackFields {
        self.set(name, value);
        self
    }

    /// The value of a field (any spelling [`TrackFields::set`] accepts).
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(&canonical(name)).map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Every field, sorted by name.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// Every field [`TrackInfo::field`] gives for `t` (title, artist, album
    /// artist with its artist fallback, length as `m:ss`, …), plus `folder`
    /// (the path without the file name), `length_ms` (when the length is
    /// known) and `subsong` (CUE sub-tracks).
    pub fn from_track(t: &TrackInfo) -> TrackFields {
        let mut f = TrackFields::new();
        for name in TRACK_NAMES {
            if let Some(value) = t.field(name) {
                f.set(name, value);
            }
        }
        if !t.is_stream() {
            f.set("folder", t.folder());
        }
        if t.duration_ms > 0 {
            f.set("length_ms", t.duration_ms.to_string());
        }
        if t.subsong > 0 {
            f.set("subsong", t.subsong.to_string());
        }
        f
    }

    /// The fields that have the same value in every one of `tracks` (an album
    /// selection shares `album` and `album artist`, not `title`); empty for
    /// no tracks.
    pub fn common(tracks: &[TrackFields]) -> TrackFields {
        let Some((first, rest)) = tracks.split_first() else {
            return TrackFields::new();
        };
        let mut out = first.clone();
        out.0
            .retain(|name, value| rest.iter().all(|t| t.0.get(name) == Some(value)));
        out
    }
}

impl FieldSource for TrackFields {
    fn field(&self, name: &str) -> Option<String> {
        self.get(name).map(str::to_owned)
    }
}

/// An event as a field source for hook arguments: `%event%` is the kind,
/// then the track fields, then the extra values.
pub(crate) struct EventFields<'a>(pub &'a Event);

impl FieldSource for EventFields<'_> {
    fn field(&self, name: &str) -> Option<String> {
        if name == "event" {
            return Some(self.0.kind.as_str().to_string());
        }
        if let Some(v) = self.0.fields.get(name) {
            return Some(v.to_string());
        }
        self.0.extra.get(name).and_then(value_text)
    }
}

/// Expands each template into exactly one argument (never split on spaces;
/// a template that expands to nothing gives an empty argument).
pub fn expand(templates: &[String], src: &dyn FieldSource) -> Vec<String> {
    templates.iter().map(|t| expand_one(t, src)).collect()
}

/// Expands one template.
pub fn expand_one(template: &str, src: &dyn FieldSource) -> String {
    Format::parse(template).eval(src)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::event::EventKind;

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn harbour() -> TrackFields {
        TrackFields::new()
            .with("artist", "Northern Static")
            .with("title", "Harbour Lights")
            .with("album", "Low Tide Radio")
            .with("date", "2019")
            .with(
                "path",
                r"C:\Music\Northern Static\Low Tide Radio\03 Harbour Lights.flac",
            )
    }

    #[test]
    fn names_are_canonical() {
        let mut f = TrackFields::new();
        f.set(" Album Artist ", "Mara Velden");
        f.set("YEAR", "2021");
        f.set("Track", "7");
        assert_eq!(f.get("album artist"), Some("Mara Velden"));
        assert_eq!(f.get("albumartist"), Some("Mara Velden"));
        assert_eq!(f.get("date"), Some("2021"));
        assert_eq!(f.get("year"), Some("2021"));
        assert_eq!(f.get("tracknumber"), Some("7"));
        assert_eq!(
            f.iter().collect::<Vec<_>>(),
            [
                ("album artist", "Mara Velden"),
                ("date", "2021"),
                ("tracknumber", "7")
            ]
        );
        f.set("year", "  ");
        assert_eq!(f.get("date"), None);
        f.set("  ", "ignored");
        assert_eq!(f.len(), 2);
    }

    #[test]
    fn each_template_is_one_argument() {
        let args = expand(
            &strings(&[
                "%path%",
                "--title=%title%",
                "%artist% - %title%",
                "[(%comment%)]",
                "%nothing%",
                "literal with spaces",
                "100%%",
            ]),
            &harbour(),
        );
        assert_eq!(
            args,
            [
                r"C:\Music\Northern Static\Low Tide Radio\03 Harbour Lights.flac",
                "--title=Harbour Lights",
                "Northern Static - Harbour Lights",
                "",
                "",
                "literal with spaces",
                "100%",
            ]
        );
    }

    #[test]
    fn optional_blocks_and_aliases() {
        let f = harbour();
        assert_eq!(
            expand_one("%album%[ (%year%)]", &f),
            "Low Tide Radio (2019)"
        );
        assert_eq!(expand_one("%album%[ (%genre%)]", &f), "Low Tide Radio");
        // `album artist` falls back to `artist` in the format engine.
        assert_eq!(expand_one("%album artist%", &f), "Northern Static");
        assert_eq!(expand_one("%ARTIST%", &f), "Northern Static");
    }

    #[test]
    fn from_track_fills_the_track_fields() {
        let t = TrackInfo {
            path: r"D:\Rips\Album.flac".to_string(),
            subsong: 3,
            title: "Glass Orchard".to_string(),
            artist: "Mara Velden".to_string(),
            album: "Orchard".to_string(),
            date: "2020".to_string(),
            track_no: 3,
            duration_ms: 245_000,
            codec: "FLAC".to_string(),
            rating: 4,
            ..TrackInfo::default()
        };
        let f = TrackFields::from_track(&t);
        assert_eq!(f.get("title"), Some("Glass Orchard"));
        assert_eq!(f.get("album artist"), Some("Mara Velden"));
        assert_eq!(f.get("tracknumber"), Some("3"));
        assert_eq!(f.get("length"), Some("4:05"));
        assert_eq!(f.get("length_ms"), Some("245000"));
        assert_eq!(f.get("rating"), Some("4"));
        assert_eq!(f.get("playcount"), Some("0"));
        assert_eq!(f.get("filename"), Some("Album.flac"));
        assert_eq!(f.get("folder"), Some(r"D:\Rips"));
        assert_eq!(f.get("subsong"), Some("3"));
        assert_eq!(f.get("genre"), None);
        let stream = TrackInfo {
            path: "https://radio.example/stream".to_string(),
            ..TrackInfo::default()
        };
        let s = TrackFields::from_track(&stream);
        assert_eq!(s.get("folder"), None);
        assert_eq!(s.get("title"), Some("https://radio.example/stream"));
    }

    #[test]
    fn common_keeps_shared_values() {
        let a = harbour();
        let b = harbour()
            .with("title", "Undertow")
            .with("path", r"C:\Music\x.flac");
        let c = TrackFields::common(&[a.clone(), b]);
        assert_eq!(c.get("album"), Some("Low Tide Radio"));
        assert_eq!(c.get("artist"), Some("Northern Static"));
        assert_eq!(c.get("title"), None);
        assert_eq!(c.get("path"), None);
        assert_eq!(TrackFields::common(std::slice::from_ref(&a)), a);
        assert!(TrackFields::common(&[]).is_empty());
        let other = TrackFields::new().with("title", "Harbour Lights");
        assert_eq!(
            TrackFields::common(&[a, other]).iter().collect::<Vec<_>>(),
            [("title", "Harbour Lights")]
        );
    }

    #[test]
    fn event_fields_add_kind_and_extras() {
        let e = Event::track(EventKind::RatingChanged, harbour())
            .with("old_rating", 2)
            .with("title", "shadowed by the track");
        let src = EventFields(&e);
        assert_eq!(
            expand_one("%event%: %title% %old_rating%->%rating%", &src),
            "rating_changed: Harbour Lights 2->"
        );
        assert_eq!(expand_one("[x%missing%]", &src), "");
    }

    #[test]
    fn serializes_as_a_sorted_object() {
        let f = TrackFields::new().with("title", "T").with("artist", "A");
        assert_eq!(
            serde_json::to_string(&f).expect("json"),
            r#"{"artist":"A","title":"T"}"#
        );
    }
}

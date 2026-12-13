//! Editable tag fields (README §7.7 Properties, §11): display names, multi-value text
//! and the field list of a file. Format specifics (which native item holds a field)
//! live in `native`.

use lofty::prelude::ItemKey;
use lofty::tag::TagType;
use std::collections::BTreeMap;
use std::path::Path;

pub(crate) const ARTIST: &str = "Artist";
pub(crate) const TITLE: &str = "Title";
pub(crate) const ALBUM: &str = "Album";
pub(crate) const DATE: &str = "Date";
pub(crate) const GENRE: &str = "Genre";
pub(crate) const TRACK: &str = "Track number";
pub(crate) const TRACKS: &str = "Total tracks";
pub(crate) const ALBUM_ARTIST: &str = "Album artist";
pub(crate) const DISC: &str = "Disc number";
pub(crate) const DISCS: &str = "Total discs";
pub(crate) const COMPOSER: &str = "Composer";
pub(crate) const COMMENT: &str = "Comment";

/// Standard fields in Properties order; always listed by read_fields, even when empty.
pub const STANDARD: &[&str] = &[
    "Artist",
    "Title",
    "Album",
    "Date",
    "Genre",
    "Track number",
    "Total tracks",
    "Album artist",
    "Disc number",
    "Total discs",
    "Composer",
    "Comment",
];

/// Standard names reached through aliases: upper case, without spaces, `_` and `-`.
const ALIASES: &[(&str, &str)] = &[
    ("ARTIST", ARTIST),
    ("TITLE", TITLE),
    ("ALBUM", ALBUM),
    ("DATE", DATE),
    ("YEAR", DATE),
    ("GENRE", GENRE),
    ("TRACK", TRACK),
    ("TRACKNUMBER", TRACK),
    ("TRACKNO", TRACK),
    ("TRACKTOTAL", TRACKS),
    ("TOTALTRACKS", TRACKS),
    ("ALBUMARTIST", ALBUM_ARTIST),
    ("DISC", DISC),
    ("DISK", DISC),
    ("DISCNUMBER", DISC),
    ("DISKNUMBER", DISC),
    ("DISCTOTAL", DISCS),
    ("DISKTOTAL", DISCS),
    ("TOTALDISCS", DISCS),
    ("TOTALDISKS", DISCS),
    ("COMPOSER", COMPOSER),
    ("COMMENT", COMMENT),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub values: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Fields {
    pub fields: Vec<Field>,
    pub writable: bool,
}

/// Field values by display name (only names with values).
pub(crate) type FieldMap = BTreeMap<String, Vec<String>>;

/// Valid field key: Vorbis comment rules (ASCII 0x20–0x7D without `=`), 1–255 chars.
fn valid_key(s: &str) -> bool {
    (1..=255).contains(&s.len()) && s.bytes().all(|b| (0x20..=0x7D).contains(&b) && b != b'=')
}

fn squash(upper: &str) -> String {
    upper
        .chars()
        .filter(|c| !matches!(c, ' ' | '_' | '-'))
        .collect()
}

/// Standard name an upper-case key is an alias of.
fn alias(upper: &str) -> Option<&'static str> {
    let s = squash(upper);
    ALIASES.iter().find(|(a, _)| *a == s).map(|(_, n)| *n)
}

/// True for a `YEAR`-style key: read as Date only when no real date exists.
pub(crate) fn is_year_alias(key: &str) -> bool {
    squash(&key.trim().to_ascii_uppercase()) == "YEAR"
}

/// Upper-case names that are never fields: lyrics, ReplayGain and technical values
/// (writes keep them untouched).
pub(crate) fn is_hidden(upper: &str) -> bool {
    const NAMES: &[&str] = &[
        "LYRICS",
        "UNSYNCEDLYRICS",
        "UNSYNCED LYRICS",
        "SYNCEDLYRICS",
        "METADATA_BLOCK_PICTURE",
        "COVERART",
        "COVERARTMIME",
        "ITUNSMPB",
        "ITUNNORM",
        "ITUNPGAP",
    ];
    const PREFIXES: &[&str] = &["REPLAYGAIN_", "R128_", "MP3GAIN_"];
    NAMES.contains(&upper) || PREFIXES.iter().any(|p| upper.starts_with(p))
}

/// Names for lofty keys that have no Vorbis comment key.
fn extra_name(key: &ItemKey) -> Option<&'static str> {
    Some(match key {
        ItemKey::IntegerBpm => "BPM",
        ItemKey::OriginalAlbumTitle => "ORIGINALALBUM",
        ItemKey::OriginalArtist => "ORIGINALARTIST",
        ItemKey::OriginalLyricist => "ORIGINALLYRICIST",
        ItemKey::ComposerSortOrder => "COMPOSERSORT",
        ItemKey::Description => "DESCRIPTION",
        _ => return None,
    })
}

/// Display name of a lofty item key; `None` when it is not an editable field.
pub(crate) fn display_of(key: &ItemKey) -> Option<String> {
    let standard = match key {
        ItemKey::TrackTitle => TITLE,
        ItemKey::TrackArtist => ARTIST,
        ItemKey::AlbumTitle => ALBUM,
        ItemKey::RecordingDate | ItemKey::Year => DATE,
        ItemKey::Genre => GENRE,
        ItemKey::TrackNumber => TRACK,
        ItemKey::TrackTotal => TRACKS,
        ItemKey::AlbumArtist => ALBUM_ARTIST,
        ItemKey::DiscNumber => DISC,
        ItemKey::DiscTotal => DISCS,
        ItemKey::Composer => COMPOSER,
        ItemKey::Comment => COMMENT,
        ItemKey::Lyrics
        | ItemKey::ReplayGainAlbumGain
        | ItemKey::ReplayGainAlbumPeak
        | ItemKey::ReplayGainTrackGain
        | ItemKey::ReplayGainTrackPeak
        | ItemKey::Unknown(_) => return None,
        _ => "",
    };
    if !standard.is_empty() {
        return Some(standard.to_string());
    }
    if let Some(k) = key.map_key(TagType::VorbisComments, false) {
        let upper = k.to_ascii_uppercase();
        return (!is_hidden(&upper)).then_some(upper);
    }
    extra_name(key).map(str::to_string)
}

/// The lofty key behind a non-standard display name, when lofty knows one.
pub(crate) fn known_key(name: &str) -> Option<ItemKey> {
    match ItemKey::from_key(TagType::VorbisComments, name) {
        ItemKey::Unknown(_) => match name {
            "ORIGINALALBUM" => Some(ItemKey::OriginalAlbumTitle),
            "ORIGINALARTIST" => Some(ItemKey::OriginalArtist),
            "ORIGINALLYRICIST" => Some(ItemKey::OriginalLyricist),
            "COMPOSERSORT" => Some(ItemKey::ComposerSortOrder),
            "DESCRIPTION" => Some(ItemKey::Description),
            _ => None,
        },
        k => Some(k),
    }
}

/// Display name for a user-typed field name: standard names match case-insensitively and
/// common aliases map to them ("ARTIST", "albumartist", "ALBUM ARTIST", "TRACKNUMBER",
/// "TRACKTOTAL"/"TOTALTRACKS", "DISCNUMBER", "DISCTOTAL"/"TOTALDISCS", "DATE"/"YEAR", ...);
/// anything else becomes the trimmed upper-case text. None when empty or not a valid key
/// (e.g. contains '=' or control characters).
///
/// Keys lofty knows map to their Vorbis comment name ("ORGANIZATION" → "LABEL"); names
/// of hidden items (lyrics, ReplayGain, cover art) are not fields and give None too.
pub fn canonical_name(name: &str) -> Option<String> {
    let name = name.trim();
    if !valid_key(name) {
        return None;
    }
    let upper = name.to_ascii_uppercase();
    if let Some(n) = alias(&upper) {
        return Some(n.to_string());
    }
    if is_hidden(&upper) {
        return None;
    }
    match ItemKey::from_key(TagType::VorbisComments, &upper) {
        ItemKey::Unknown(_) => Some(upper),
        key => display_of(&key),
    }
}

/// Whether the field holds several values (Artist, Album artist, Genre, Composer, and
/// custom fields); "; " separates them in the UI.
pub fn is_multi(name: &str) -> bool {
    match canonical_name(name) {
        Some(n) => {
            matches!(n.as_str(), ARTIST | ALBUM_ARTIST | GENRE | COMPOSER)
                || !STANDARD.contains(&n.as_str())
        }
        None => false,
    }
}

/// Number fields: their value must be digits.
pub(crate) fn is_number(name: &str) -> bool {
    matches!(name, TRACK | TRACKS | DISC | DISCS)
}

/// UI text of values: joined with "; ".
pub fn join(values: &[String]) -> String {
    values.join("; ")
}

/// UI text → values for `name`: multi-value fields split on ";" (trimmed, empty parts
/// dropped); other fields give one trimmed value; blank text gives no values.
pub fn split(name: &str, text: &str) -> Vec<String> {
    if is_multi(name) {
        text.split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    } else {
        let t = text.trim();
        if t.is_empty() {
            Vec::new()
        } else {
            vec![t.to_string()]
        }
    }
}

/// Field list in Properties order: standard names first (always), then the others
/// sorted by name.
pub(crate) fn to_fields(map: &FieldMap, writable: bool) -> Fields {
    let mut fields: Vec<Field> = STANDARD
        .iter()
        .map(|n| Field {
            name: (*n).to_string(),
            values: map.get(*n).cloned().unwrap_or_default(),
        })
        .collect();
    fields.extend(
        map.iter()
            .filter(|(n, v)| !STANDARD.contains(&n.as_str()) && !v.is_empty())
            .map(|(n, v)| Field {
                name: n.clone(),
                values: v.clone(),
            }),
    );
    Fields { fields, writable }
}

/// Every editable field of a file (standard ones first in STANDARD order, then the others
/// sorted by name) and whether the format can be written.
pub fn read_fields(path: &Path) -> Result<Fields, String> {
    super::native::read_fields(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_canonical() {
        for (typed, want) in [
            ("ARTIST", Some("Artist")),
            ("albumartist", Some("Album artist")),
            ("ALBUM ARTIST", Some("Album artist")),
            ("album_artist", Some("Album artist")),
            (" Track number ", Some("Track number")),
            ("TRACKNUMBER", Some("Track number")),
            ("TRACKTOTAL", Some("Total tracks")),
            ("TOTALTRACKS", Some("Total tracks")),
            ("DISCNUMBER", Some("Disc number")),
            ("DISCTOTAL", Some("Total discs")),
            ("TOTALDISCS", Some("Total discs")),
            ("DATE", Some("Date")),
            ("year", Some("Date")),
            ("comment", Some("Comment")),
            ("mood", Some("MOOD")),
            ("Organization", Some("LABEL")),
            ("isrc", Some("ISRC")),
            ("bpm", Some("BPM")),
            ("my field", Some("MY FIELD")),
            ("", None),
            ("   ", None),
            ("A=B", None),
            ("A\u{1}B", None),
            ("ŞARKI", None),
            ("LYRICS", None),
            ("REPLAYGAIN_TRACK_GAIN", None),
        ] {
            assert_eq!(canonical_name(typed).as_deref(), want, "{typed:?}");
        }
        for n in STANDARD {
            assert_eq!(canonical_name(n).as_deref(), Some(*n));
        }
    }

    #[test]
    fn multi_values_split_and_join() {
        assert!(is_multi("Artist") && is_multi("genre") && is_multi("MOOD"));
        assert!(!is_multi("Title") && !is_multi("Track number") && !is_multi("Comment"));
        assert_eq!(split("Artist", " A ; B;; "), vec!["A", "B"]);
        assert_eq!(split("Title", " A ; B "), vec!["A ; B"]);
        assert_eq!(split("Title", "   "), Vec::<String>::new());
        assert_eq!(split("MOOD", ""), Vec::<String>::new());
        assert_eq!(join(&["A".into(), "B".into()]), "A; B");
    }

    #[test]
    fn known_keys_use_vorbis_names() {
        assert_eq!(display_of(&ItemKey::Label).as_deref(), Some("LABEL"));
        assert_eq!(display_of(&ItemKey::IntegerBpm).as_deref(), Some("BPM"));
        assert_eq!(display_of(&ItemKey::Year).as_deref(), Some("Date"));
        assert_eq!(display_of(&ItemKey::Lyrics), None);
        assert_eq!(display_of(&ItemKey::ReplayGainTrackGain), None);
        assert_eq!(
            known_key("ORIGINALALBUM"),
            Some(ItemKey::OriginalAlbumTitle)
        );
        assert_eq!(known_key("LABEL"), Some(ItemKey::Label));
        assert_eq!(known_key("MY FIELD"), None);
    }
}

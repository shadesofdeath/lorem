//! Album-level tag checks over library records.
//!
//! Tracks are grouped into album units by folder and album title: tracks in one folder
//! whose album titles have the same [`text_key`] form one album, and disc folders
//! (`CD1`, `Disc 2`, `Disk 03 - …`) count as their parent folder, so a multi-disc album
//! in disc subfolders is one unit. Grouping by folder rather than by album artist keeps
//! compilations without album-artist tags together. Tracks without an album title
//! belong to no unit (only the missing-tag check applies to them).
//!
//! Per album unit: inconsistent album artist, mixed years (or, within one year, mixed
//! date spellings), track-number gaps, duplicate track numbers, inconsistent track
//! totals and numbers beyond the total (all per disc; a missing disc number counts as
//! disc 1, and a disc whose numbering continues the previous disc's is only checked
//! for inner gaps), and missing cover art. Per folder: more than one album. Per track:
//! missing required tags.
//!
//! The result is data only ([`IssueKind`] carries the facts); the UI words it.

use super::normalize::text_key;
use super::record::TrackRecord;
use crate::library::db::year_of;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Track numbers above this are bogus tags, not albums with gaps.
const MAX_TRACK_NO: u32 = 999;

/// At most this many missing numbers are listed per disc.
const MAX_LISTED_GAPS: usize = 200;

/// A tag field the missing-tag check can require.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TagField {
    Title,
    Artist,
    Album,
    AlbumArtist,
    Date,
    Genre,
    TrackNumber,
    TrackTotal,
    DiscNumber,
}

impl TagField {
    /// Whether `r` lacks this field.
    pub fn is_missing(self, r: &TrackRecord<'_>) -> bool {
        let empty = |s: &str| s.trim().is_empty();
        match self {
            TagField::Title => empty(r.title),
            TagField::Artist => empty(r.artist),
            TagField::Album => empty(r.album),
            TagField::AlbumArtist => empty(r.album_artist),
            TagField::Date => empty(r.date),
            TagField::Genre => empty(r.genre),
            TagField::TrackNumber => r.track_no == 0,
            TagField::TrackTotal => r.track_total == 0,
            TagField::DiscNumber => r.disc_no == 0,
        }
    }
}

/// Settings of [`check_consistency`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsistencyOptions {
    /// Fields every track should have (default: artist, title, album, date, genre,
    /// track number).
    pub required: Vec<TagField>,
    /// Albums with fewer numbered tracks are not checked for gaps (default 2: a single
    /// track kept from an album is not reported as an incomplete album).
    pub min_tracks_for_gaps: usize,
    /// Report albums without any cover art (default on).
    pub check_cover: bool,
}

impl Default for ConsistencyOptions {
    fn default() -> ConsistencyOptions {
        ConsistencyOptions {
            required: vec![
                TagField::Artist,
                TagField::Title,
                TagField::Album,
                TagField::Date,
                TagField::Genre,
                TagField::TrackNumber,
            ],
            min_tracks_for_gaps: 2,
            check_cover: true,
        }
    }
}

/// One album unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlbumGroup {
    /// Album title as the first track spells it.
    pub album: String,
    /// The first album artist found, else the first track's artist.
    pub artist: String,
    /// Folder of the album (the parent of disc folders), as the first track spells it.
    pub folder: String,
    /// Indices into the input, by disc and track number.
    pub tracks: Vec<usize>,
}

/// One finding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub kind: IssueKind,
    /// The album unit (index into [`ConsistencyReport::albums`]) it concerns, if any.
    pub album: Option<usize>,
    /// The tracks it concerns (indices into the input).
    pub tracks: Vec<usize>,
}

/// What is wrong. Disc numbers are as tagged, with 0 (not set) counted as 1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssueKind {
    /// A track lacks required fields (one track per issue).
    MissingTags { fields: Vec<TagField> },
    /// The album's tracks state different album artists; `values` are the distinct
    /// spellings, sorted, with `""` for tracks that have none.
    InconsistentAlbumArtist { values: Vec<String> },
    /// The album's tracks state different years (sorted).
    MixedYears { years: Vec<i64> },
    /// Same year, but different date spellings (`2001` / `2001-05-01`; sorted).
    MixedDates { dates: Vec<String> },
    /// Track numbers missing on a disc (from 1, or from the first number when the disc
    /// continues the previous disc's numbering, up to the highest number or the stated
    /// total); at most 200 listed.
    TrackNumberGaps { disc: u32, missing: Vec<u32> },
    /// Several tracks of a disc have the same number.
    DuplicateTrackNumber { disc: u32, track_no: u32 },
    /// The tracks of a disc state different totals (sorted).
    InconsistentTrackTotal { disc: u32, totals: Vec<u32> },
    /// Track numbers above the disc's stated total; `track_no` is the highest.
    TrackBeyondTotal {
        disc: u32,
        track_no: u32,
        total: u32,
    },
    /// No track of the album has cover art.
    MissingCover,
    /// A folder holds tracks of several albums (display titles, sorted).
    MixedAlbumsInFolder { folder: String, albums: Vec<String> },
}

/// Album units and findings of [`check_consistency`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConsistencyReport {
    /// Sorted by folder, then album.
    pub albums: Vec<AlbumGroup>,
    /// Album findings in album order, then folder findings, then missing tags in input
    /// order.
    pub issues: Vec<Issue>,
}

/// Whether a folder name is a disc folder: `CD1`, `cd 2`, `Disc 01`, `Disk-3`,
/// `Disc 1 - Title`.
fn is_disc_folder(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    ["disc", "disk", "cd"].iter().any(|p| {
        lower.strip_prefix(p).is_some_and(|rest| {
            rest.trim_start_matches([' ', '-', '_', '.', '#'])
                .starts_with(|c: char| c.is_ascii_digit())
        })
    })
}

/// The folder an album in `folder` belongs to: its parent for a disc folder.
fn album_folder(folder: &str) -> &str {
    match folder.rfind(['\\', '/']) {
        Some(i) if is_disc_folder(&folder[i + 1..]) => &folder[..i],
        _ => folder,
    }
}

/// Case-insensitive identity of a folder path.
fn folder_key(folder: &str) -> String {
    folder.replace('/', "\\").to_lowercase()
}

/// Folder identities: one per case-insensitive path, computed once per spelling.
#[derive(Default)]
struct Folders<'a> {
    by_spelling: HashMap<&'a str, usize>,
    by_key: HashMap<String, usize>,
    /// Key and first spelling of each identity.
    list: Vec<(String, &'a str)>,
}

impl<'a> Folders<'a> {
    fn id(&mut self, spelling: &'a str) -> usize {
        if let Some(&id) = self.by_spelling.get(spelling) {
            return id;
        }
        let key = folder_key(spelling);
        let next = self.list.len();
        let id = *self.by_key.entry(key.clone()).or_insert(next);
        if id == next {
            self.list.push((key, spelling));
        }
        self.by_spelling.insert(spelling, id);
        id
    }
}

/// Albums found in one folder.
#[derive(Default)]
struct FolderAlbums<'a> {
    /// Album key → first spelling.
    albums: BTreeMap<String, &'a str>,
    /// Tracks with an album title, in input order.
    tracks: Vec<usize>,
}

/// Finds the album units and the issues of `records`.
pub fn check_consistency(
    records: &[TrackRecord<'_>],
    options: &ConsistencyOptions,
) -> ConsistencyReport {
    let mut folders = Folders::default();
    let mut unit_of: HashMap<(usize, String), usize> = HashMap::new();
    let mut units: Vec<Vec<usize>> = Vec::new();
    // Per actual folder (disc folders on their own).
    let mut folder_albums: HashMap<usize, FolderAlbums<'_>> = HashMap::new();
    let mut track_unit: Vec<Option<usize>> = vec![None; records.len()];
    for (i, r) in records.iter().enumerate() {
        let album = text_key(r.album);
        if album.is_empty() {
            continue;
        }
        let raw = r.folder();
        let folder = folders.id(raw);
        let root = folders.id(album_folder(raw));
        let entry = folder_albums.entry(folder).or_default();
        entry.albums.entry(album.clone()).or_insert(r.album.trim());
        entry.tracks.push(i);
        let next = units.len();
        let unit = *unit_of.entry((root, album)).or_insert(next);
        if unit == next {
            units.push(Vec::new());
        }
        units[unit].push(i);
        track_unit[i] = Some(unit);
    }

    // Album units in folder, then album order.
    let mut order: Vec<((String, String), usize)> = unit_of
        .into_iter()
        .map(|((root, album), unit)| ((folders.list[root].0.clone(), album), unit))
        .collect();
    order.sort();
    let mut renumber = vec![0usize; units.len()];
    let mut report = ConsistencyReport::default();
    for (new, (_, unit)) in order.iter().enumerate() {
        renumber[*unit] = new;
        let mut tracks = std::mem::take(&mut units[*unit]);
        tracks.sort_by_key(|&i| (disc(&records[i]), records[i].track_no, i));
        let first = &records[tracks[0]];
        let artist = tracks
            .iter()
            .map(|&i| records[i].album_artist.trim())
            .find(|a| !a.is_empty())
            .unwrap_or(first.artist.trim());
        report.albums.push(AlbumGroup {
            album: first.album.trim().to_string(),
            artist: artist.to_string(),
            folder: album_folder(first.folder()).to_string(),
            tracks,
        });
    }
    for (index, album) in report.albums.iter().enumerate() {
        album_issues(records, album, index, options, &mut report.issues);
    }

    // Folders holding several albums.
    let mut mixed: Vec<(&str, &str, FolderAlbums<'_>)> = folder_albums
        .into_iter()
        .filter(|(_, f)| f.albums.len() > 1)
        .map(|(id, f)| (folders.list[id].0.as_str(), folders.list[id].1, f))
        .collect();
    mixed.sort_by_key(|&(key, _, _)| key);
    for (_, folder, f) in mixed {
        let albums: BTreeSet<String> = f.albums.values().map(|s| s.to_string()).collect();
        report.issues.push(Issue {
            kind: IssueKind::MixedAlbumsInFolder {
                folder: folder.to_string(),
                albums: albums.into_iter().collect(),
            },
            album: None,
            tracks: f.tracks,
        });
    }

    // Missing tags.
    let mut required = options.required.clone();
    required.sort();
    required.dedup();
    for (i, r) in records.iter().enumerate() {
        let fields: Vec<TagField> = required
            .iter()
            .copied()
            .filter(|f| f.is_missing(r))
            .collect();
        if !fields.is_empty() {
            report.issues.push(Issue {
                kind: IssueKind::MissingTags { fields },
                album: track_unit[i].map(|u| renumber[u]),
                tracks: vec![i],
            });
        }
    }
    report
}

/// Disc number with "not set" counted as disc 1.
fn disc(r: &TrackRecord<'_>) -> u32 {
    r.disc_no.max(1)
}

/// The issues of one album unit.
fn album_issues(
    records: &[TrackRecord<'_>],
    album: &AlbumGroup,
    index: usize,
    options: &ConsistencyOptions,
    out: &mut Vec<Issue>,
) {
    let tracks = &album.tracks;
    let mut push = |kind: IssueKind, tracks: Vec<usize>| {
        out.push(Issue {
            kind,
            album: Some(index),
            tracks,
        });
    };

    let artists: BTreeSet<&str> = tracks
        .iter()
        .map(|&i| records[i].album_artist.trim())
        .collect();
    if artists.len() > 1 {
        push(
            IssueKind::InconsistentAlbumArtist {
                values: artists.iter().map(|s| s.to_string()).collect(),
            },
            tracks.clone(),
        );
    }

    let dated: Vec<usize> = tracks
        .iter()
        .copied()
        .filter(|&i| !records[i].date.trim().is_empty())
        .collect();
    let years: BTreeSet<i64> = dated
        .iter()
        .filter_map(|&i| year_of(records[i].date))
        .collect();
    let dates: BTreeSet<&str> = dated.iter().map(|&i| records[i].date.trim()).collect();
    if years.len() > 1 {
        push(
            IssueKind::MixedYears {
                years: years.into_iter().collect(),
            },
            dated,
        );
    } else if dates.len() > 1 {
        push(
            IssueKind::MixedDates {
                dates: dates.iter().map(|s| s.to_string()).collect(),
            },
            dated,
        );
    }

    // Per disc: track number → tracks.
    let mut discs: BTreeMap<u32, BTreeMap<u32, Vec<usize>>> = BTreeMap::new();
    for &i in tracks {
        let r = &records[i];
        if r.track_no > 0 {
            discs
                .entry(disc(r))
                .or_default()
                .entry(r.track_no)
                .or_default()
                .push(i);
        }
    }
    let numbered: usize = discs
        .values()
        .map(|d| d.values().map(Vec::len).sum::<usize>())
        .sum();
    let mut previous_max: Option<u32> = None;
    for (&d, numbers) in &discs {
        let disc_tracks: Vec<usize> = tracks
            .iter()
            .copied()
            .filter(|&i| disc(&records[i]) == d)
            .collect();
        let totals: BTreeSet<u32> = disc_tracks
            .iter()
            .map(|&i| records[i].track_total)
            .filter(|&t| t > 0)
            .collect();
        let (lowest, highest) = match (numbers.keys().next(), numbers.keys().next_back()) {
            (Some(&lo), Some(&hi)) => (lo, hi),
            _ => continue,
        };
        let total = if totals.len() == 1 {
            totals.iter().next().copied()
        } else {
            None
        };

        if numbered >= options.min_tracks_for_gaps.max(1) {
            let continues = d > 1 && previous_max.is_some_and(|m| lowest == m + 1);
            let from = if continues { lowest } else { 1 };
            let to = highest.max(total.unwrap_or(0));
            if to <= MAX_TRACK_NO {
                let missing: Vec<u32> = (from..=to)
                    .filter(|n| !numbers.contains_key(n))
                    .take(MAX_LISTED_GAPS)
                    .collect();
                if !missing.is_empty() {
                    push(
                        IssueKind::TrackNumberGaps { disc: d, missing },
                        disc_tracks.clone(),
                    );
                }
            }
        }
        previous_max = Some(highest);

        for (&n, with) in numbers {
            if with.len() > 1 {
                push(
                    IssueKind::DuplicateTrackNumber {
                        disc: d,
                        track_no: n,
                    },
                    with.clone(),
                );
            }
        }

        if totals.len() > 1 {
            push(
                IssueKind::InconsistentTrackTotal {
                    disc: d,
                    totals: totals.iter().copied().collect(),
                },
                disc_tracks.clone(),
            );
        } else if let Some(t) = total.filter(|&t| highest > t) {
            let beyond: Vec<usize> = numbers
                .range(t + 1..)
                .flat_map(|(_, with)| with.iter().copied())
                .collect();
            push(
                IssueKind::TrackBeyondTotal {
                    disc: d,
                    track_no: highest,
                    total: t,
                },
                beyond,
            );
        }
    }

    if options.check_cover && !tracks.iter().any(|&i| records[i].has_cover) {
        push(IssueKind::MissingCover, tracks.clone());
    }
}

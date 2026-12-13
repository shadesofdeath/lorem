//! Duplicate tracks: records whose normalized tags agree and whose lengths are close,
//! grouped with a suggested keeper.
//!
//! Keys come from [`super::normalize`] (case, diacritics, punctuation and spacing do not
//! matter; Turkish `İ`/`ı` aware; "feat." parts optionally ignored; remaster notes
//! ignored, version notes such as "(Live)" or "(Remix)" kept apart except in
//! [`Strictness::Loose`]). Records with the same key are hashed into one bucket, sorted
//! by length and split wherever a length is more than the tolerance away from the
//! previous one or from the first of its group, so no group spans more than the
//! tolerance: O(n log n) overall.
//!
//! Records without a title or without a length are never duplicates. A group whose
//! members all have the same path (one file listed twice) is not reported.

use super::normalize::{album_key, artist_key, title_key};
use super::record::TrackRecord;
use std::cmp::Ordering;
use std::collections::HashMap;

/// What must agree for two tracks to be duplicates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Strictness {
    /// Artist, title and album; lengths within 1 s.
    Strict,
    /// Artist and title; lengths within 3 s.
    #[default]
    Normal,
    /// Title only, version notes ignored too; lengths within 3 s.
    Loose,
}

impl Strictness {
    /// Largest length difference within a group.
    pub fn tolerance_ms(self) -> u64 {
        match self {
            Strictness::Strict => 1_000,
            Strictness::Normal | Strictness::Loose => 3_000,
        }
    }
}

/// Settings of [`find_duplicates`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DuplicateOptions {
    pub strictness: Strictness,
    /// Leave "feat. X" / "ft. X" / "featuring X" parts out of titles and artists.
    pub ignore_featuring: bool,
}

impl Default for DuplicateOptions {
    fn default() -> DuplicateOptions {
        DuplicateOptions {
            strictness: Strictness::Normal,
            ignore_featuring: true,
        }
    }
}

/// Tracks found to be the same song.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateGroup {
    /// Index (into the input) of the suggested keeper: the first of `members`.
    pub keeper: usize,
    /// Indices into the input, best keeper first ([`compare_quality`]; ties keep the
    /// input order). At least two.
    pub members: Vec<usize>,
}

/// Which of two duplicates is the better keeper (`Greater`: `a`): lossless first, then
/// higher bit depth, higher sample rate, higher bitrate, more tags, more plays and
/// finally the higher rating.
pub fn compare_quality(a: &TrackRecord<'_>, b: &TrackRecord<'_>) -> Ordering {
    a.lossless
        .cmp(&b.lossless)
        .then(a.bits.cmp(&b.bits))
        .then(a.sample_rate.cmp(&b.sample_rate))
        .then(a.bitrate_kbps.cmp(&b.bitrate_kbps))
        .then(a.tag_count.cmp(&b.tag_count))
        .then(a.play_count.cmp(&b.play_count))
        .then(a.rating.cmp(&b.rating))
}

/// The bucket key of a record; `None` when it cannot have duplicates.
fn key(r: &TrackRecord<'_>, options: DuplicateOptions) -> Option<String> {
    if r.duration_ms == 0 {
        return None;
    }
    let loose = options.strictness == Strictness::Loose;
    let mut key = title_key(r.title, options.ignore_featuring, !loose);
    if key.is_empty() {
        return None;
    }
    if !loose {
        let artist = if r.artist.trim().is_empty() {
            r.album_artist
        } else {
            r.artist
        };
        key.push('\u{1F}');
        key.push_str(&artist_key(artist, options.ignore_featuring));
    }
    if options.strictness == Strictness::Strict {
        key.push('\u{1F}');
        key.push_str(&album_key(r.album));
    }
    Some(key)
}

/// The duplicate groups among `records`, ordered by their lowest input index.
pub fn find_duplicates(
    records: &[TrackRecord<'_>],
    options: DuplicateOptions,
) -> Vec<DuplicateGroup> {
    let mut buckets: HashMap<String, Vec<usize>> = HashMap::with_capacity(records.len());
    for (i, r) in records.iter().enumerate() {
        if let Some(k) = key(r, options) {
            buckets.entry(k).or_default().push(i);
        }
    }
    let tolerance = options.strictness.tolerance_ms();
    let length = |i: usize| records[i].duration_ms;
    let mut groups = Vec::new();
    for mut members in buckets.into_values() {
        if members.len() < 2 {
            continue;
        }
        members.sort_by_key(|&i| (length(i), i));
        let mut start = 0;
        for k in 1..=members.len() {
            let split = members.get(k).is_none_or(|&i| {
                length(i) - length(members[k - 1]) > tolerance
                    || length(i) - length(members[start]) > tolerance
            });
            if split {
                if k - start >= 2 {
                    if let Some(g) = group(records, &members[start..k]) {
                        groups.push(g);
                    }
                }
                start = k;
            }
        }
    }
    groups.sort_by_key(|g| g.members.iter().min().copied());
    groups
}

/// A group of the records at `members` (≥ 2), best first; `None` when they are all the
/// same file.
fn group(records: &[TrackRecord<'_>], members: &[usize]) -> Option<DuplicateGroup> {
    let first = records[members[0]].path;
    if members
        .iter()
        .all(|&i| records[i].path.eq_ignore_ascii_case(first))
    {
        return None;
    }
    let mut members = members.to_vec();
    members.sort_by(|&a, &b| compare_quality(&records[b], &records[a]).then(a.cmp(&b)));
    Some(DuplicateGroup {
        keeper: members[0],
        members,
    })
}

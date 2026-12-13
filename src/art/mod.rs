//! Album art (README §12): local lookup ([`local`]: embedded picture, folder
//! files), online sources ([`musicbrainz`]: MusicBrainz + Cover Art Archive),
//! the disk cache ([`cache`]) and the resolution order tying them together
//! ([`lookup`]).

pub mod cache;
pub mod local;
pub mod lookup;
pub mod musicbrainz;

use std::path::PathBuf;

/// Where a cover came from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Source {
    /// Picture in the audio file's tags (the front cover, else the first one).
    Embedded,
    /// Image file in the audio file's folder (`cover.jpg`, …).
    Folder(PathBuf),
    /// MusicBrainz + Cover Art Archive, downloaded now or earlier (disk cache).
    Online,
}

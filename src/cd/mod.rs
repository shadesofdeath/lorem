//! Audio CDs (Faz 39, beyond README §3): playing a disc's tracks
//! (`cdda://D:/3` playlist items), naming them (CD-Text, MusicBrainz disc ID
//! lookup) and ripping them (secure reading, read offset correction,
//! AccurateRip verification, the converter's encoders, the tag writer).
//!
//! - [`toc`]: the table of contents and its IOCTL buffers;
//! - [`discid`]: MusicBrainz and FreeDB disc IDs;
//! - [`cdtext`]: CD-Text packs;
//! - [`drive`]: the [`drive::CdDrive`] trait, the system drive and the mock;
//! - [`reader`]: offset-corrected, retried and secure sector reads;
//! - [`accuraterip`]: IDs, database response, v1/v2 checksums;
//! - [`access`]: one shared session per drive letter, the read offsets;
//! - [`decoder`]: a track as an engine decoder, read ahead on a thread;
//! - [`meta`]: track names and playlist items;
//! - [`rip`]: the rip pipeline and its log;
//! - [`uri`]: `cdda://` locations.
//!
//! Only [`drive::SystemDrive`] touches a real drive, and only when the user
//! plays or rips a disc; tests and snapshots use [`drive::MockDrive`].

pub mod access;
pub mod accuraterip;
pub mod cdtext;
pub mod decoder;
pub mod discid;
pub mod drive;
pub mod meta;
pub mod reader;
pub mod rip;
pub mod toc;
pub mod uri;

/// Bytes of a CD-DA sector: 588 frames of 16-bit stereo.
pub const SECTOR_BYTES: usize = 2352;
/// Sample frames per sector.
pub const SECTOR_FRAMES: usize = 588;
/// Sectors per second.
pub const SECTORS_PER_SECOND: u32 = 75;
/// Red Book sample rate.
pub const RATE: u32 = 44_100;

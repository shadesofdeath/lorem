//! Lyrics: LRC parsing, LRCLIB client, panel behaviour.
//!
//! Sources (README §13.1): [`embedded`] tags, [`local`] files, the [`cache`]
//! of LRCLIB answers and [`lrclib`] itself; [`resolve`] combines them in order.

pub mod cache;
pub mod embedded;
pub mod local;
pub mod lrc;
pub mod lrclib;
pub mod resolve;

pub use cache::{key, CachedLyrics, LyricsCache};

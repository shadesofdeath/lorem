//! Album art disk cache (README §12): `%LOCALAPPDATA%\Lorem\art\<key>_<px>.png`
//! (the caller passes the folder: [`crate::config::Paths::art_cache_dir`]),
//! kept under a total size limit ([`DEFAULT_LIMIT`], 200 MB) by evicting the
//! least recently used entries.
//!
//! - File name: [`file_name`] — the album [`key`] as 16 lower-case hex digits,
//!   `_`, the longer image side in pixels: `9d4e1c2a3b4f5a6e_500.png`.
//! - Recency is the file's last-write time: [`Cache::put`] stamps a new entry,
//!   [`Cache::get`] stamps the entry it returns. It survives restarts without
//!   an index file that could be corrupted or contended; readers (threads or
//!   processes) only ever update a timestamp. Stamps strictly increase within
//!   a process, so the order of quick successive uses is kept.
//! - An entry is written to a temporary file in the same folder and renamed
//!   into place, so no reader ever sees a half-written PNG; an entry deleted
//!   or replaced by someone else while being read is simply a miss.
//! - When a `put` takes the total over the limit, entries are deleted oldest
//!   first until it fits again. Other files in the folder are left alone,
//!   except temporaries abandoned for more than ten minutes.
//! - [`Cache`] is `Send + Sync`; every method blocks on file I/O (art thread).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use crate::sys::d2d::{Gfx, PixelImage};
use crate::sys::wic;
use crate::sys::SysResult;
use crate::util::text::{fnv1a64, fold};

/// Total size limit of the app's cache: 200 MB as Windows counts it
/// (200 MiB, README §12).
pub const DEFAULT_LIMIT: u64 = 200 * 1024 * 1024;

/// PNG file signature.
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// `FILE_WRITE_ATTRIBUTES`: enough access to change a timestamp.
const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;

/// Abandoned temporary files older than this are deleted during eviction.
const STALE_TEMP: Duration = Duration::from_secs(600);

/// Cache key of an album: FNV-1a 64 over the UTF-8 of `album_artist|album`,
/// both trimmed and folded with [`fold`] (Unicode lower case, Turkish
/// `I/ı/İ` → `i`) — the same folding the library tree groups albums by, so
/// one album node is one cache key. Equals `app::fixture::art_key` for the
/// demo albums. Callers pass the artist when the album artist is empty.
pub fn key(album_artist: &str, album: &str) -> u64 {
    let text = format!("{}|{}", fold(album_artist.trim()), fold(album.trim()));
    fnv1a64(text.as_bytes())
}

/// Cache file name: `<key as 16 lower-case hex digits>_<px>.png`.
pub fn file_name(key: u64, px: u32) -> String {
    format!("{key:016x}_{px}.png")
}

/// `(key, px)` of a cache file name.
pub fn parse_file_name(name: &str) -> Option<(u64, u32)> {
    let stem = name.strip_suffix(".png")?;
    let (hex, px) = stem.split_once('_')?;
    let lower_hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    if hex.len() != 16 || !hex.bytes().all(lower_hex) {
        return None;
    }
    if px.is_empty() || !px.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((u64::from_str_radix(hex, 16).ok()?, px.parse().ok()?))
}

/// One cache file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEntry {
    pub key: u64,
    pub px: u32,
    pub size: u64,
    /// Last write = last use.
    pub last_used: SystemTime,
}

/// The disk cache (see the module docs).
#[derive(Debug)]
pub struct Cache {
    dir: PathBuf,
    /// Total size limit in bytes (Preferences › Album Art may change it).
    limit: AtomicU64,
    state: Mutex<State>,
    /// Serialises eviction scans within the process.
    evicting: Mutex<()>,
}

#[derive(Debug)]
struct State {
    /// Total size of all entries as last scanned plus later puts (None = unknown).
    total: Option<u64>,
    /// Last timestamp handed out.
    last_stamp: SystemTime,
}

impl Cache {
    /// Cache in `dir` (created on the first `put`) with a total size limit in bytes.
    pub fn new(dir: impl Into<PathBuf>, limit: u64) -> Cache {
        Cache {
            dir: dir.into(),
            limit: AtomicU64::new(limit),
            state: Mutex::new(State {
                total: None,
                last_stamp: SystemTime::UNIX_EPOCH,
            }),
            evicting: Mutex::new(()),
        }
    }

    /// The app's cache: `paths.art_cache_dir()` with [`DEFAULT_LIMIT`].
    pub fn for_paths(paths: &crate::config::Paths) -> Cache {
        Cache::new(paths.art_cache_dir(), DEFAULT_LIMIT)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn limit(&self) -> u64 {
        self.limit.load(Ordering::Relaxed)
    }

    /// A new total size limit (Preferences › Album Art › cache size); entries
    /// beyond it are evicted at once, least recently used first. Returns the
    /// remaining total.
    pub fn set_limit(&self, limit: u64) -> u64 {
        self.limit.store(limit, Ordering::Relaxed);
        self.evict()
    }

    /// Deletes every entry (Preferences › Album Art › Clear cache) and returns
    /// how many went. Other files in the folder are left alone; an entry still
    /// being written by another thread may survive (it is complete and valid).
    pub fn clear(&self) -> io::Result<usize> {
        let _guard = self.evicting.lock().unwrap_or_else(PoisonError::into_inner);
        let mut removed = 0;
        let mut failed = None;
        let mut left: u64 = 0;
        for entry in self.scan() {
            match fs::remove_file(self.path(entry.key, entry.px)) {
                Ok(()) => removed += 1,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    left += entry.size;
                    failed = Some(e);
                }
            }
        }
        self.lock().total = Some(left);
        match failed {
            Some(e) if removed == 0 => Err(e),
            _ => Ok(removed),
        }
    }

    /// Path of the entry `(key, px)`, whether or not it exists.
    pub fn path(&self, key: u64, px: u32) -> PathBuf {
        self.dir.join(file_name(key, px))
    }

    /// The PNG stored for `(key, px)`, marked as just used. A file that is not
    /// a PNG is deleted and reported as a miss.
    pub fn get(&self, key: u64, px: u32) -> Option<Vec<u8>> {
        let path = self.path(key, px);
        let data = fs::read(&path).ok()?;
        if !data.starts_with(PNG_SIGNATURE) {
            self.remove(key, px);
            return None;
        }
        let stamp = self.stamp();
        // A failed stamp only costs recency (e.g. the entry was just evicted).
        let _ = OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .open(&path)
            .and_then(|f| f.set_modified(stamp));
        Some(data)
    }

    /// Stores `png` as `(key, px)` (replacing an older one) and evicts least
    /// recently used entries while the total exceeds the limit. Data that does
    /// not start with the PNG signature is refused (`InvalidInput`); an entry
    /// larger than the whole limit is not stored.
    pub fn put(&self, key: u64, px: u32, png: &[u8]) -> io::Result<()> {
        if !png.starts_with(PNG_SIGNATURE) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a PNG"));
        }
        let limit = self.limit();
        if png.len() as u64 > limit {
            return Ok(());
        }
        fs::create_dir_all(&self.dir)?;
        let target = self.path(key, px);
        static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let temp = self.dir.join(format!(
            "{}.{}-{}.tmp",
            file_name(key, px),
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let written = File::create(&temp).and_then(|mut f| {
            f.write_all(png)?;
            f.set_modified(self.stamp())
        });
        let old_size = fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
        if let Err(e) = written.and_then(|()| fs::rename(&temp, &target)) {
            let _ = fs::remove_file(&temp);
            return Err(e);
        }
        let over = {
            let mut state = self.lock();
            match state.total.as_mut() {
                Some(total) => {
                    *total = total.saturating_sub(old_size) + png.len() as u64;
                    *total > limit
                }
                None => true,
            }
        };
        if over {
            self.evict();
        }
        Ok(())
    }

    /// Deletes the entry `(key, px)` (e.g. when it no longer decodes).
    pub fn remove(&self, key: u64, px: u32) {
        let path = self.path(key, px);
        let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if fs::remove_file(&path).is_ok() {
            if let Some(total) = self.lock().total.as_mut() {
                *total = total.saturating_sub(size);
            }
        }
    }

    /// All entries, least recently used first (the eviction order).
    pub fn entries(&self) -> Vec<CacheEntry> {
        let mut entries = self.scan();
        entries.sort_by(|a, b| {
            a.last_used
                .cmp(&b.last_used)
                .then(a.key.cmp(&b.key))
                .then(a.px.cmp(&b.px))
        });
        entries
    }

    /// Total size of all entries (scans the folder).
    pub fn total_size(&self) -> u64 {
        self.scan().iter().map(|e| e.size).sum()
    }

    /// Deletes least recently used entries until the total fits the limit and
    /// returns the remaining total.
    pub fn evict(&self) -> u64 {
        let _guard = self.evicting.lock().unwrap_or_else(PoisonError::into_inner);
        let entries = self.entries();
        let limit = self.limit();
        let mut total: u64 = entries.iter().map(|e| e.size).sum();
        for entry in &entries {
            if total <= limit {
                break;
            }
            match fs::remove_file(self.path(entry.key, entry.px)) {
                Ok(()) => total -= entry.size,
                Err(e) if e.kind() == io::ErrorKind::NotFound => total -= entry.size,
                Err(_) => {}
            }
        }
        self.lock().total = Some(total);
        total
    }

    /// Lists the entries; deletes abandoned temporary files on the way.
    fn scan(&self) -> Vec<CacheEntry> {
        let Ok(dir) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let now = SystemTime::now();
        let mut entries = Vec::new();
        for item in dir.flatten() {
            let Ok(name) = item.file_name().into_string() else {
                continue;
            };
            let Ok(meta) = item.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if let Some((key, px)) = parse_file_name(&name) {
                entries.push(CacheEntry {
                    key,
                    px,
                    size: meta.len(),
                    last_used: modified,
                });
            } else if name.ends_with(".tmp")
                && name
                    .split_once(".png.")
                    .is_some_and(|(n, _)| parse_file_name(&format!("{n}.png")).is_some())
                && now.duration_since(modified).unwrap_or_default() > STALE_TEMP
            {
                let _ = fs::remove_file(item.path());
            }
        }
        entries
    }

    /// A last-use timestamp: now, but always later than the previous one.
    fn stamp(&self) -> SystemTime {
        let mut state = self.lock();
        let now = SystemTime::now();
        let stamp = if now > state.last_stamp {
            now
        } else {
            state.last_stamp + Duration::from_micros(1)
        };
        state.last_stamp = stamp;
        stamp
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// `bytes` (any image WIC decodes) scaled with WIC's high-quality cubic
/// filter so the longer side is at most `px` (0 = original size; never
/// enlarged), as a PNG for the cache.
pub fn scale_to_png(gfx: &Gfx, bytes: &[u8], px: u32) -> SysResult<Vec<u8>> {
    to_png(gfx, &wic::decode_bytes(gfx, bytes, px, 0)?)
}

/// PNG of a decoded image (its premultiplied pixels turned back into the
/// straight alpha PNG stores).
pub fn to_png(gfx: &Gfx, image: &PixelImage) -> SysResult<Vec<u8>> {
    let mut bgra = image.data.clone();
    unpremultiply(&mut bgra);
    wic::encode_png_bgra(gfx, image.w, image.h, &bgra)
}

/// Premultiplied BGRA → straight BGRA, in place.
fn unpremultiply(bgra: &mut [u8]) {
    for px in bgra.chunks_exact_mut(4) {
        let a = u32::from(px[3]);
        if a == 0 || a == 255 {
            continue;
        }
        for c in &mut px[..3] {
            *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_round_trip() {
        assert_eq!(
            file_name(0x0123_4567_89ab_cdef, 500),
            "0123456789abcdef_500.png"
        );
        assert_eq!(file_name(1, 32), "0000000000000001_32.png");
        assert_eq!(
            parse_file_name("0123456789abcdef_500.png"),
            Some((0x0123_4567_89ab_cdef, 500))
        );
        for bad in [
            "0123456789ABCDEF_500.png",
            "0123456789abcde_500.png",
            "0123456789abcdef_.png",
            "0123456789abcdef_5x.png",
            "0123456789abcdef_500.jpg",
            "0123456789abcdef_500.png.1-2.tmp",
            "notes.txt",
        ] {
            assert_eq!(parse_file_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn unpremultiply_restores_straight_alpha() {
        // Opaque and fully transparent pixels stay; half alpha doubles.
        let mut px = [10, 20, 30, 255, 0, 0, 0, 0, 50, 64, 100, 128];
        unpremultiply(&mut px);
        assert_eq!(px, [10, 20, 30, 255, 0, 0, 0, 0, 100, 128, 199, 128]);
    }
}

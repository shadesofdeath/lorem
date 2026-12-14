//! In-memory track store: id → metadata. Playlists hold only ids (§15 "Sanal liste").

use super::external::{self, ExternalTags, Overlay};
use super::track::TrackInfo;
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

#[derive(Default)]
pub struct TrackStore {
    by_id: HashMap<u32, Arc<TrackInfo>, BuildHasherDefault<IdHasher>>,
    /// [`key_hash`] of a track's `path#subsong` (path lowercased) → its id. The key
    /// itself is not kept: the stored track has it (a 150,000-track playlist saved
    /// ~15 MB of key strings and 300,000 allocations this way).
    by_key: HashMap<u64, u32, BuildHasherDefault<IdHasher>>,
    /// Further ids whose keys have a hash already in `by_key`.
    alike: HashMap<u64, Vec<u32>>,
    next_id: u32,
    /// External tags (Faz 47): every track taken in gets its overlay.
    external: ExternalTags,
}

/// Hasher of track ids. They are handed out here (or are library row ids), so one
/// multiplication spreads them well; the default SipHash costs more than the rest of
/// a lookup, and a 150,000-track playlist is looked up whole for its group headers and
/// for the status bar's total time.
#[derive(Default)]
struct IdHasher(u64);

const GOLDEN: u64 = 0x9E37_79B9_7F4A_7C15;

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(8) ^ u64::from(b)).wrapping_mul(GOLDEN);
        }
    }

    fn write_u32(&mut self, n: u32) {
        self.0 = (self.0 ^ u64::from(n)).wrapping_mul(GOLDEN);
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0 ^ n).wrapping_mul(GOLDEN);
    }
}

impl TrackStore {
    pub fn new() -> TrackStore {
        TrackStore {
            next_id: 1,
            ..Default::default()
        }
    }

    pub fn get(&self, id: u32) -> Option<&Arc<TrackInfo>> {
        self.by_id.get(&id)
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    /// Id of an existing `path#subsong`, if known.
    pub fn find(&self, path: &str, subsong: u32) -> Option<u32> {
        self.find_hashed(key_hash(path, subsong), path, subsong)
    }

    fn find_hashed(&self, hash: u64, path: &str, subsong: u32) -> Option<u32> {
        let is_key = |id: &u32| {
            self.by_id
                .get(id)
                .is_some_and(|t| t.subsong == subsong && same_lowercase(&t.path, path))
        };
        if let Some(&id) = self.by_key.get(&hash).filter(|id| is_key(id)) {
            return Some(id);
        }
        self.alike.get(&hash)?.iter().copied().find(|id| is_key(id))
    }

    /// Inserts or replaces a track (matched by path + subsong); returns its id.
    /// Tracks with an album get their album art key (§12) here, whatever their
    /// source, and tracks with external tags (Faz 47) their overlay.
    pub fn upsert(&mut self, mut t: TrackInfo) -> u32 {
        if let Some(o) = self.external.get(&t.path, t.subsong) {
            external::apply(&mut t, o);
        }
        if t.art_key == 0 && !t.album.trim().is_empty() {
            let artist = if t.album_artist.trim().is_empty() {
                &t.artist
            } else {
                &t.album_artist
            };
            t.art_key = crate::art::cache::key(artist, &t.album);
        }
        let hash = key_hash(&t.path, t.subsong);
        self.upsert_hashed(t, hash)
    }

    fn upsert_hashed(&mut self, mut t: TrackInfo, hash: u64) -> u32 {
        let id = match self.find_hashed(hash, &t.path, t.subsong) {
            Some(id) => id,
            None => {
                let id = if t.id != 0 && !self.by_id.contains_key(&t.id) {
                    t.id
                } else {
                    self.next_id
                };
                self.next_id = self.next_id.max(id + 1);
                match self.by_key.entry(hash) {
                    Entry::Vacant(v) => {
                        v.insert(id);
                    }
                    Entry::Occupied(_) => self.alike.entry(hash).or_default().push(id),
                }
                id
            }
        };
        t.id = id;
        self.by_id.insert(id, Arc::new(t));
        id
    }

    /// Takes track `id` out of the store (the Library search window drops rows it no
    /// longer shows).
    pub fn remove(&mut self, id: u32) -> Option<Arc<TrackInfo>> {
        let hash = self.by_id.get(&id).map(|t| key_hash(&t.path, t.subsong))?;
        self.remove_hashed(id, hash)
    }

    fn remove_hashed(&mut self, id: u32, hash: u64) -> Option<Arc<TrackInfo>> {
        let t = self.by_id.remove(&id)?;
        if self.by_key.get(&hash) == Some(&id) {
            self.by_key.remove(&hash);
            if let Some(more) = self.alike.get_mut(&hash) {
                if let Some(next) = more.pop() {
                    self.by_key.insert(hash, next);
                }
                if more.is_empty() {
                    self.alike.remove(&hash);
                }
            }
        } else if let Some(more) = self.alike.get_mut(&hash) {
            more.retain(|&other| other != id);
            if more.is_empty() {
                self.alike.remove(&hash);
            }
        }
        Some(t)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<TrackInfo>> {
        self.by_id.values()
    }

    /// The external tags the store applies (Faz 47).
    pub fn external(&self) -> &ExternalTags {
        &self.external
    }

    /// All external tags anew (the library's list at start-up): the tracks
    /// held now take theirs.
    pub fn replace_external(&mut self, tags: ExternalTags) {
        self.external = tags;
        if self.external.is_empty() {
            return;
        }
        let hits: Vec<TrackInfo> = self
            .by_id
            .values()
            .filter(|t| self.external.get(&t.path, t.subsong).is_some())
            .map(|t| TrackInfo::clone(t))
            .collect();
        for t in hits {
            self.upsert(t);
        }
    }

    /// The overlay of `path#subsong` (empty: none); the track, when held,
    /// takes it at once. A field taken out of the overlay keeps the value it
    /// showed until the file is read again. Returns the track's id.
    pub fn set_external(&mut self, path: &str, subsong: u32, o: Overlay) -> Option<u32> {
        self.external.set(path, subsong, o);
        let id = self.find(path, subsong)?;
        let t = TrackInfo::clone(self.by_id.get(&id)?);
        Some(self.upsert(t))
    }

    /// A file moved (Faz 22 organizer): its external tags follow.
    pub fn rename_external(&mut self, old: &str, new: &str) -> usize {
        self.external.rename(old, new)
    }
}

/// FNV-1a of `path` lowercased (as `str::to_lowercase` does it) and `subsong`: tracks
/// are the same when both are.
fn key_hash(path: &str, subsong: u32) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |b: u8| h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    if path.is_ascii() {
        path.bytes().for_each(|b| eat(b.to_ascii_lowercase()));
    } else {
        path.to_lowercase().bytes().for_each(&mut eat);
    }
    eat(b'#');
    subsong.to_le_bytes().into_iter().for_each(eat);
    h
}

/// `a.to_lowercase() == b.to_lowercase()`, without copies for ASCII paths.
fn same_lowercase(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_hash_apart() {
        use std::hash::BuildHasher;
        let b = BuildHasherDefault::<IdHasher>::default();
        let hashes: std::collections::HashSet<u64> =
            (0..10_000u32).map(|i| b.hash_one(i)).collect();
        assert_eq!(hashes.len(), 10_000);
        // Neighbouring ids take different buckets (low bits) and mostly different
        // tags (top seven bits) of a small table.
        let low: std::collections::HashSet<u64> = (0..64u32).map(|i| b.hash_one(i) & 63).collect();
        assert_eq!(low.len(), 64);
        let tags: std::collections::HashSet<u64> =
            (0..64u32).map(|i| b.hash_one(i) >> 57).collect();
        assert!(tags.len() > 32, "{} of 64", tags.len());
    }

    #[test]
    fn upsert_dedupes_by_path() {
        let mut s = TrackStore::new();
        let a = s.upsert(TrackInfo {
            path: "C:\\a.flac".into(),
            ..Default::default()
        });
        let b = s.upsert(TrackInfo {
            path: "c:\\A.FLAC".into(),
            title: "x".into(),
            ..Default::default()
        });
        assert_eq!(a, b);
        assert_eq!(s.len(), 1);
        assert_eq!(s.get(a).map(|t| t.title.as_str()), Some("x"));
        // Unicode case too (as `to_lowercase` folds it), and subsongs apart.
        let c = s.upsert(TrackInfo {
            path: "C:\\Müzik\\Işık.flac".into(),
            ..Default::default()
        });
        assert_eq!(s.find("c:\\MÜZIK\\işık.FLAC", 0), Some(c));
        assert_eq!(s.find("c:\\müzik\\işık.flac", 1), None);
        let kelvin = s.upsert(TrackInfo {
            path: "C:\\\u{212A}.flac".into(),
            ..Default::default()
        });
        assert_eq!(s.find("c:\\k.flac", 0), Some(kelvin));
        let d = s.upsert(TrackInfo {
            path: "C:\\a.flac".into(),
            subsong: 2,
            ..Default::default()
        });
        assert_ne!(d, a);
        assert_eq!(s.find("C:\\A.flac", 2), Some(d));
        assert_eq!(s.find("C:\\b.flac", 0), None);
    }

    #[test]
    fn keys_with_the_same_hash_stay_apart() {
        let mut s = TrackStore::new();
        let t = |path: &str, title: &str| TrackInfo {
            path: path.into(),
            title: title.into(),
            ..Default::default()
        };
        let a = s.upsert_hashed(t("C:\\a.flac", "A"), 7);
        let b = s.upsert_hashed(t("C:\\b.flac", "B"), 7);
        let c = s.upsert_hashed(t("C:\\c.flac", "C"), 7);
        assert_eq!(s.len(), 3);
        assert_eq!(s.find_hashed(7, "c:\\B.FLAC", 0), Some(b));
        assert_eq!(s.find_hashed(7, "c:\\c.flac", 0), Some(c));
        assert_eq!(s.find_hashed(7, "c:\\d.flac", 0), None);
        // Replacing one keeps its id.
        assert_eq!(s.upsert_hashed(t("C:\\A.FLAC", "A2"), 7), a);
        assert_eq!(s.get(a).map(|t| t.title.as_str()), Some("A2"));
        assert_eq!(s.upsert_hashed(t("C:\\b.flac", "B2"), 7), b);
        assert_eq!(s.len(), 3);
        // Removing keeps the others findable, whichever held the hash.
        assert!(s.remove_hashed(a, 7).is_some());
        assert_eq!(s.find_hashed(7, "C:\\a.flac", 0), None);
        assert_eq!(s.find_hashed(7, "C:\\b.flac", 0), Some(b));
        assert_eq!(s.find_hashed(7, "C:\\c.flac", 0), Some(c));
        assert!(s.remove_hashed(c, 7).is_some());
        assert_eq!(s.find_hashed(7, "C:\\b.flac", 0), Some(b));
        assert!(s.remove_hashed(c, 7).is_none());
        assert!(s.remove_hashed(b, 7).is_some());
        assert!(s.is_empty() && s.by_key.is_empty() && s.alike.is_empty());
        let d = s.upsert(t("C:\\d.flac", "D"));
        assert_eq!(s.remove(d).map(|t| t.title.clone()).as_deref(), Some("D"));
        assert_eq!(s.find("c:\\D.FLAC", 0), None);
    }

    /// Faz 47: tracks taken in get their external tags, the overlay wins
    /// over the file's values and follows a rename.
    #[test]
    fn external_tags_lie_over_tracks_taken_in() {
        let mut s = TrackStore::new();
        let a = s.upsert(TrackInfo {
            path: "C:\\a.flac".into(),
            genre: "Rock".into(),
            ..Default::default()
        });
        let mut o = Overlay::new();
        o.insert("Genre".into(), vec!["Jazz".into()]);
        let mut tags = ExternalTags::default();
        tags.set("c:\\A.flac", 0, o.clone());
        s.replace_external(tags);
        assert_eq!(s.get(a).map(|t| t.genre.as_str()), Some("Jazz"));
        // A fresh read of the file (Rock) still shows the library's value.
        s.upsert(TrackInfo {
            path: "C:\\a.flac".into(),
            genre: "Rock".into(),
            ..Default::default()
        });
        assert_eq!(s.get(a).map(|t| t.genre.as_str()), Some("Jazz"));
        let mut cue = Overlay::new();
        cue.insert("Title".into(), vec!["Region".into()]);
        assert_eq!(s.set_external("C:\\a.flac", 2, cue), None, "not held");
        let b = s.upsert(TrackInfo {
            path: "C:\\a.flac".into(),
            subsong: 2,
            title: "From sheet".into(),
            ..Default::default()
        });
        assert_eq!(s.get(b).map(|t| t.title.as_str()), Some("Region"));
        assert_eq!(s.rename_external("C:\\a.flac", "D:\\b.flac"), 2);
        assert!(s.external().get("D:\\b.flac", 2).is_some());
        assert!(s.external().get("C:\\a.flac", 0).is_none());
    }

    #[test]
    fn upsert_sets_the_album_art_key() {
        let mut s = TrackStore::new();
        let t = |artist: &str, album_artist: &str, album: &str| TrackInfo {
            path: format!("C:\\{artist}{album_artist}{album}.flac"),
            artist: artist.into(),
            album_artist: album_artist.into(),
            album: album.into(),
            ..Default::default()
        };
        let a = s.upsert(t("Mara Velden", "", "Glass Harbour"));
        let b = s.upsert(t("Guest", "Mara Velden", "Glass Harbour"));
        let c = s.upsert(t("Mara Velden", "", ""));
        let key = |id: u32| s.get(id).map(|t| t.art_key);
        assert_eq!(
            key(a),
            Some(crate::art::cache::key("Mara Velden", "Glass Harbour"))
        );
        assert_eq!(key(a), key(b), "album artist first, then artist");
        assert_eq!(key(c), Some(0), "no album, no key");
    }
}

//! In-memory track store: id → metadata. Playlists hold only ids (§15 "Sanal liste").

use super::track::TrackInfo;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Default)]
pub struct TrackStore {
    by_id: HashMap<u32, Arc<TrackInfo>>,
    by_key: HashMap<String, u32>,
    next_id: u32,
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
        self.by_key.get(&key(path, subsong)).copied()
    }

    /// Inserts or replaces a track (matched by path + subsong); returns its id.
    /// Tracks with an album get their album art key (§12) here, whatever their source.
    pub fn upsert(&mut self, mut t: TrackInfo) -> u32 {
        if t.art_key == 0 && !t.album.trim().is_empty() {
            let artist = if t.album_artist.trim().is_empty() {
                &t.artist
            } else {
                &t.album_artist
            };
            t.art_key = crate::art::cache::key(artist, &t.album);
        }
        let k = key(&t.path, t.subsong);
        let id = match self.by_key.get(&k) {
            Some(&id) => id,
            None => {
                let id = if t.id != 0 && !self.by_id.contains_key(&t.id) {
                    t.id
                } else {
                    self.next_id
                };
                self.next_id = self.next_id.max(id + 1);
                self.by_key.insert(k, id);
                id
            }
        };
        t.id = id;
        self.by_id.insert(id, Arc::new(t));
        id
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<TrackInfo>> {
        self.by_id.values()
    }
}

fn key(path: &str, subsong: u32) -> String {
    format!("{}#{}", path.to_lowercase(), subsong)
}

#[cfg(test)]
mod tests {
    use super::*;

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

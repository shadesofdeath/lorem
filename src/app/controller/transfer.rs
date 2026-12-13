//! Files dropped from Explorer (§15 "Sürükle-bırak") and the clipboard (§15
//! "Pano"): internal track references, `CF_HDROP` and text paths / URLs.

use super::*;
use crate::app::loader::is_playlist_file;
use crate::playlist::format::is_url;
use crate::tags::read::is_audio;
use std::path::{Path, PathBuf};

/// Magic of the private clipboard format ("Lorem.Tracks").
const CLIP_MAGIC: &[u8; 4] = b"LRM1";

/// What Copy / Cut put on the clipboard.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipData {
    /// `CF_HDROP` (local files only).
    pub files: Vec<PathBuf>,
    /// `CF_UNICODETEXT`: one path or URL per line.
    pub text: String,
    /// The private format: process id + track ids.
    pub private: Vec<u8>,
}

/// What the clipboard holds for Paste.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PasteData {
    pub files: Vec<PathBuf>,
    pub text: Option<String>,
    pub private: Option<Vec<u8>>,
}

/// Encodes track ids of this process for the private clipboard format.
pub fn encode_refs(ids: &[u32]) -> Vec<u8> {
    let mut v = Vec::with_capacity(12 + ids.len() * 4);
    v.extend_from_slice(CLIP_MAGIC);
    v.extend_from_slice(&std::process::id().to_le_bytes());
    v.extend_from_slice(&(ids.len() as u32).to_le_bytes());
    for id in ids {
        v.extend_from_slice(&id.to_le_bytes());
    }
    v
}

/// Track ids from the private format, if it was written by this process.
pub fn decode_refs(bytes: &[u8]) -> Option<Vec<u32>> {
    let rest = bytes.strip_prefix(CLIP_MAGIC)?;
    let word = |i: usize| -> Option<u32> {
        let b = rest.get(i * 4..i * 4 + 4)?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    if word(0)? != std::process::id() {
        return None;
    }
    let n = word(1)? as usize;
    (0..n).map(|k| word(2 + k)).collect()
}

/// Paths and URLs in pasted text (one per line; quotes trimmed).
pub fn text_locations(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(|l| l.trim().trim_matches('"').trim())
        .filter(|l| !l.is_empty())
        .filter(|l| is_url(l) || Path::new(l).is_absolute())
        .map(PathBuf::from)
        .collect()
}

/// Files Explorer may drop here: audio files, folders and playlist files.
fn droppable(paths: &[PathBuf]) -> bool {
    paths
        .iter()
        .any(|p| p.is_dir() || is_audio(p) || is_playlist_file(p))
}

impl Controller {
    // ----- Explorer drops ------------------------------------------------------

    /// An Explorer drag entered the window; true = it can be dropped here.
    pub fn drop_enter(&mut self, paths: &[PathBuf], x: i32, y: i32) -> bool {
        self.dropping = droppable(paths);
        if self.dropping {
            self.drop_over(x, y);
        }
        self.dropping
    }

    /// The drag moved: the insertion line follows over the list.
    pub fn drop_over(&mut self, x: i32, y: i32) -> bool {
        if !self.dropping {
            return false;
        }
        self.mouse = (x, y);
        let rows = self.f.rows;
        let over_list = x >= rows.x && x < rows.right() && self.can_edit(self.m.active);
        if over_list && rows.contains(x, y) {
            let gap = self.gap_at(y);
            self.set_insert_mark(Some(gap));
        } else {
            self.set_insert_mark(None);
        }
        if over_list {
            self.drag_autoscroll(y);
        } else {
            self.fx.timers.push((TIMER_DRAG_SCROLL, None));
        }
        true
    }

    pub fn drop_leave(&mut self) {
        self.dropping = false;
        self.set_insert_mark(None);
        self.fx.timers.push((TIMER_DRAG_SCROLL, None));
    }

    /// Files were dropped at (x, y): over a tab they go to the end of that
    /// playlist, over the list into the gap under the pointer, elsewhere to the
    /// end of the active playlist.
    pub fn drop_files(&mut self, gfx: &Gfx, paths: Vec<PathBuf>, x: i32, y: i32) {
        let mark = self.u.insert_mark;
        self.drop_leave();
        if !droppable(&paths) {
            return;
        }
        let (pl, at) = match hit_test(&self.m, &self.u, &self.f, x, y) {
            Hit::Tab(i) if self.can_edit(i) => (i, usize::MAX),
            _ => {
                let pl = self.editable_target(gfx);
                let at = if pl == self.m.active {
                    mark.unwrap_or(usize::MAX)
                } else {
                    usize::MAX
                };
                (pl, at)
            }
        };
        if let Some(id) = self.m.playlists.get(pl).map(|p| p.file_id) {
            self.fx
                .load
                .push((paths, AddMode::Insert { playlist: id, at }));
        }
    }

    // ----- clipboard -------------------------------------------------------------

    /// Clipboard contents for the selection of the active playlist.
    fn selection_clip(&self) -> Option<ClipData> {
        let p = self.m.active_playlist()?;
        let ids: Vec<u32> = p
            .selected()
            .iter()
            .filter_map(|&i| p.items.get(i).copied())
            .collect();
        if ids.is_empty() {
            return None;
        }
        let mut files = Vec::new();
        let mut lines = Vec::new();
        for id in &ids {
            if let Some(t) = self.m.store.get(*id) {
                if !t.is_stream() {
                    files.push(PathBuf::from(&t.path));
                }
                lines.push(t.path.clone());
            }
        }
        Some(ClipData {
            files,
            text: lines.join("\r\n"),
            private: encode_refs(&ids),
        })
    }

    pub(super) fn copy_selection(&mut self) -> bool {
        match self.selection_clip() {
            Some(c) => {
                self.fx.clipboard = Some(c);
                true
            }
            None => false,
        }
    }

    pub(super) fn cut_selection(&mut self) {
        let pl = self.m.active;
        if !self.can_edit(pl) || !self.copy_selection() {
            return;
        }
        let sel = self
            .m
            .active_playlist()
            .map(|p| p.selected())
            .unwrap_or_default();
        self.remove_items(pl, &sel);
    }

    /// Paste below the focused row (or at the end): this process's own tracks go
    /// in directly, files and text paths / URLs are loaded in the background.
    pub fn paste(&mut self, gfx: &Gfx, data: PasteData) {
        let pl = self.editable_target(gfx);
        let at = match self.m.playlists.get(pl) {
            Some(p) if pl == self.m.active => p.focus.map(|f| f + 1).unwrap_or(p.len()),
            Some(p) => p.len(),
            None => return,
        };
        if let Some(ids) = data.private.as_deref().and_then(decode_refs) {
            if !ids.is_empty() && ids.iter().all(|id| self.m.store.get(*id).is_some()) {
                self.insert_items(pl, at, &ids);
                return;
            }
        }
        let paths = if data.files.is_empty() {
            data.text.as_deref().map(text_locations).unwrap_or_default()
        } else {
            data.files
        };
        if paths.is_empty() {
            return;
        }
        if let Some(id) = self.m.playlists.get(pl).map(|p| p.file_id) {
            self.fx
                .load
                .push((paths, AddMode::Insert { playlist: id, at }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_refs_round_trip_only_in_this_process() {
        let b = encode_refs(&[3, 1, 7]);
        assert_eq!(decode_refs(&b), Some(vec![3, 1, 7]));
        let mut other = b.clone();
        other[4] ^= 0xFF; // another process id
        assert_eq!(decode_refs(&other), None);
        assert_eq!(decode_refs(b"LRM1"), None);
        assert_eq!(decode_refs(&b[..b.len() - 1]), None);
    }

    #[test]
    fn text_paths_and_urls() {
        let t = "C:\\Music\\a.flac\r\n\"D:\\b c.mp3\"\r\nrelative.mp3\r\n\r\nhttp://radio.invalid/live\n";
        assert_eq!(
            text_locations(t),
            vec![
                PathBuf::from("C:\\Music\\a.flac"),
                PathBuf::from("D:\\b c.mp3"),
                PathBuf::from("http://radio.invalid/live"),
            ]
        );
    }
}

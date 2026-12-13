//! Track metadata as used by the UI, playlists and the library database.

/// One playable item: a file, a CUE sub-track (`subsong` > 0) or a stream URL.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackInfo {
    pub id: u32,
    pub path: String,
    pub subsong: u32,
    pub title: String,
    pub artist: String,
    pub album_artist: String,
    pub album: String,
    pub date: String,
    pub genre: String,
    pub comment: String,
    pub track_no: u32,
    pub track_total: u32,
    pub disc_no: u32,
    pub disc_total: u32,
    pub duration_ms: u64,
    pub codec: String,
    /// kbps
    pub bitrate: u32,
    pub samplerate: u32,
    pub channels: u16,
    /// 0 = not applicable (lossy formats)
    pub bits: u16,
    pub lossless: bool,
    pub size: u64,
    pub mtime: i64,
    pub added: i64,
    pub rg_track_gain: Option<f32>,
    pub rg_track_peak: Option<f32>,
    pub rg_album_gain: Option<f32>,
    pub rg_album_peak: Option<f32>,
    pub rating: u8,
    pub play_count: u32,
    pub last_played: i64,
    pub has_art: bool,
    pub has_lyrics: bool,
    /// CUE region inside the image file.
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    /// Stable art identity (album artist + album hash), 0 = unknown.
    pub art_key: u64,
}

impl TrackInfo {
    pub fn is_stream(&self) -> bool {
        let p = self.path.as_bytes();
        let lower = |n: usize| p.get(..n).map(|b| b.to_ascii_lowercase());
        lower(7).as_deref() == Some(b"http://".as_slice())
            || lower(8).as_deref() == Some(b"https://".as_slice())
    }

    /// `path#subsong` — key of the stats table.
    pub fn key(&self) -> String {
        format!("{}#{}", self.path, self.subsong)
    }

    pub fn file_name(&self) -> &str {
        self.path
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(self.path.as_str())
    }

    pub fn folder(&self) -> &str {
        match self.path.rfind(['\\', '/']) {
            Some(i) => &self.path[..i],
            None => "",
        }
    }

    /// Title, or the file name without extension when untagged (the whole address
    /// for an untitled stream).
    pub fn display_title(&self) -> String {
        if !self.title.is_empty() {
            return self.title.clone();
        }
        if self.is_stream() {
            return self.path.clone();
        }
        let f = self.file_name();
        match f.rfind('.') {
            Some(i) if i > 0 && !self.is_stream() => f[..i].to_string(),
            _ => f.to_string(),
        }
    }

    pub fn album_artist_or_artist(&self) -> &str {
        if self.album_artist.is_empty() {
            &self.artist
        } else {
            &self.album_artist
        }
    }

    pub fn channels_label(&self) -> &'static str {
        match self.channels {
            1 => "mono",
            2 => "stereo",
            3 => "3ch",
            4 => "quad",
            6 => "5.1",
            8 => "7.1",
            _ => "multichannel",
        }
    }

    /// Value of a title-format / column field (names are lowercase).
    pub fn field(&self, name: &str) -> Option<String> {
        let s = |v: &str| {
            if v.is_empty() {
                None
            } else {
                Some(v.to_string())
            }
        };
        let n = |v: u32| if v == 0 { None } else { Some(v.to_string()) };
        match name {
            "title" => Some(self.display_title()),
            "artist" => s(&self.artist),
            "album artist" | "albumartist" => s(self.album_artist_or_artist()),
            "album" => s(&self.album),
            "date" | "year" => s(&self.date),
            "genre" => s(&self.genre),
            "comment" => s(&self.comment),
            "tracknumber" | "track" => n(self.track_no),
            "totaltracks" => n(self.track_total),
            "discnumber" | "disc" => n(self.disc_no),
            "totaldiscs" => n(self.disc_total),
            "codec" => s(&self.codec),
            "bitrate" => n(self.bitrate),
            "samplerate" => n(self.samplerate),
            "channels" => n(self.channels as u32),
            "length" | "duration" => Some(format_duration(self.duration_ms)),
            "filename" => s(self.file_name()),
            "path" => s(&self.path),
            "rating" => n(self.rating as u32),
            "playcount" => Some(self.play_count.to_string()),
            _ => None,
        }
    }
}

pub use crate::util::text::format_duration;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_fallbacks() {
        let t = TrackInfo {
            path: "C:\\Music\\A\\B\\03 Song.flac".into(),
            artist: "Artist".into(),
            ..Default::default()
        };
        assert_eq!(t.file_name(), "03 Song.flac");
        assert_eq!(t.folder(), "C:\\Music\\A\\B");
        assert_eq!(t.display_title(), "03 Song");
        assert_eq!(t.album_artist_or_artist(), "Artist");
        assert_eq!(t.field("album artist").as_deref(), Some("Artist"));
        assert!(!t.is_stream());
        let r = TrackInfo {
            path: "https://stream.example/live".into(),
            ..Default::default()
        };
        assert!(r.is_stream());
        assert_eq!(r.display_title(), "https://stream.example/live");
    }
}

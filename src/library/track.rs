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
    /// Several values joined with `; ` (Faz 32c; the library keeps it from schema
    /// version 5 on).
    pub composer: String,
    pub comment: String,
    /// Tempo from the `BPM` tag (Faz 44); the analysis gives 0.1 BPM steps.
    pub bpm: Option<f32>,
    /// Musical key (`INITIALKEY` / `TKEY`, Faz 44): the standard short form (`Am`)
    /// of a value that is a key, else the tag's text.
    pub key: String,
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
    /// True peak (dBTP) and loudness range (LU) of the track and its album from the
    /// last ReplayGain scan (Faz 46). Not tags: the library keeps them.
    pub true_peak: Option<f32>,
    pub lra: Option<f32>,
    pub album_true_peak: Option<f32>,
    pub album_lra: Option<f32>,
    pub rating: u8,
    pub play_count: u32,
    /// Times the listener moved on early (Faz 29).
    pub skip_count: u32,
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

    /// An audio CD track (`cdda://D:/3`, Faz 39): played from the drive, never a
    /// file on disk.
    pub fn is_cdda(&self) -> bool {
        crate::cd::uri::is_cdda(&self.path)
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

    /// The name of the folder the file is in (`C:\\Music\\A\\B\\x.flac` → `B`).
    pub fn folder_name(&self) -> &str {
        let folder = self.folder();
        folder.rsplit(['\\', '/']).next().unwrap_or(folder)
    }

    /// Title, or the file name without extension when untagged (the whole address
    /// for an untitled stream).
    pub fn display_title(&self) -> String {
        self.title_or_file_name().to_string()
    }

    /// [`TrackInfo::display_title`] without a copy.
    pub fn title_or_file_name(&self) -> &str {
        if !self.title.is_empty() {
            return &self.title;
        }
        if self.is_stream() {
            return &self.path;
        }
        let f = self.file_name();
        match f.rfind('.') {
            Some(i) if i > 0 => &f[..i],
            _ => f,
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
            "composer" => s(&self.composer),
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
            "folder" | "directory" => s(self.folder()),
            "foldername" => s(self.folder_name()),
            "path" => s(&self.path),
            "rating" => n(self.rating as u32),
            "playcount" => Some(self.play_count.to_string()),
            "skipcount" => Some(self.skip_count.to_string()),
            // Faz 44: rounded unless asked otherwise; keys in the chosen notation.
            "bpm" => self
                .bpm
                .map(|b| crate::audio::bpmkey::format_bpm(f64::from(b))),
            "bpm_exact" => self
                .bpm
                .map(|b| crate::audio::bpmkey::format_bpm_exact(f64::from(b))),
            "key" | "initialkey" => s(&self.key).map(|k| crate::library::musickey::shown(&k)),
            "key_camelot" => crate::library::musickey::Key::parse(&self.key).map(|k| k.camelot()),
            "key_openkey" => crate::library::musickey::Key::parse(&self.key).map(|k| k.open_key()),
            // Faz 46: `+0.48 dBTP`, `6.4 LU`.
            "true_peak" | "true peak" => self.true_peak.map(dbtp),
            "album_true_peak" | "album true peak" => self.album_true_peak.map(dbtp),
            "lra" => self.lra.map(lu),
            "album_lra" | "album lra" => self.album_lra.map(lu),
            _ => None,
        }
    }

    /// The tempo as shown (whole BPM), for comparisons.
    pub fn bpm_shown(&self) -> Option<i64> {
        self.bpm.map(|b| f64::from(b).round() as i64)
    }
}

pub use crate::util::text::format_duration;

fn dbtp(db: f32) -> String {
    crate::audio::replaygain::format_dbtp(f64::from(db))
}

fn lu(lu: f32) -> String {
    crate::audio::replaygain::format_lra(f64::from(lu))
}

/// A name [`TrackInfo::field`] knows, resolved once. Group headers compare
/// neighbouring tracks by the fields their format uses and format only where those
/// differ (a 150,000-track playlist has ~16,000 headers).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldId {
    Title,
    Artist,
    AlbumArtist,
    Album,
    Date,
    Genre,
    Composer,
    Comment,
    TrackNo,
    TrackTotal,
    DiscNo,
    DiscTotal,
    Codec,
    Bitrate,
    SampleRate,
    Channels,
    Duration,
    FileName,
    Folder,
    FolderName,
    Path,
    Rating,
    PlayCount,
    SkipCount,
    Bpm,
    Key,
    /// Any other name, compared through [`TrackInfo::field`] itself.
    Other(String),
}

impl FieldId {
    /// The field of a lowercase name as [`TrackInfo::field`] takes it.
    pub fn of(name: &str) -> FieldId {
        match name {
            "title" => FieldId::Title,
            "artist" => FieldId::Artist,
            "album artist" | "albumartist" => FieldId::AlbumArtist,
            "album" => FieldId::Album,
            "date" | "year" => FieldId::Date,
            "genre" => FieldId::Genre,
            "composer" => FieldId::Composer,
            "comment" => FieldId::Comment,
            "tracknumber" | "track" => FieldId::TrackNo,
            "totaltracks" => FieldId::TrackTotal,
            "discnumber" | "disc" => FieldId::DiscNo,
            "totaldiscs" => FieldId::DiscTotal,
            "codec" => FieldId::Codec,
            "bitrate" => FieldId::Bitrate,
            "samplerate" => FieldId::SampleRate,
            "channels" => FieldId::Channels,
            "length" | "duration" => FieldId::Duration,
            "filename" => FieldId::FileName,
            "folder" | "directory" => FieldId::Folder,
            "foldername" => FieldId::FolderName,
            "path" => FieldId::Path,
            "rating" => FieldId::Rating,
            "playcount" => FieldId::PlayCount,
            "skipcount" => FieldId::SkipCount,
            "bpm" => FieldId::Bpm,
            "key" | "initialkey" => FieldId::Key,
            other => FieldId::Other(other.to_string()),
        }
    }

    /// Whether `a` and `b` give the same [`TrackInfo::field`] value; without
    /// copying text, except for [`FieldId::Other`].
    pub fn same(&self, a: &TrackInfo, b: &TrackInfo) -> bool {
        match self {
            FieldId::Title => a.title_or_file_name() == b.title_or_file_name(),
            FieldId::Artist => a.artist == b.artist,
            FieldId::AlbumArtist => a.album_artist_or_artist() == b.album_artist_or_artist(),
            FieldId::Album => a.album == b.album,
            FieldId::Date => a.date == b.date,
            FieldId::Genre => a.genre == b.genre,
            FieldId::Composer => a.composer == b.composer,
            FieldId::Comment => a.comment == b.comment,
            FieldId::TrackNo => a.track_no == b.track_no,
            FieldId::TrackTotal => a.track_total == b.track_total,
            FieldId::DiscNo => a.disc_no == b.disc_no,
            FieldId::DiscTotal => a.disc_total == b.disc_total,
            FieldId::Codec => a.codec == b.codec,
            FieldId::Bitrate => a.bitrate == b.bitrate,
            FieldId::SampleRate => a.samplerate == b.samplerate,
            FieldId::Channels => a.channels == b.channels,
            // Shown in whole seconds.
            FieldId::Duration => a.duration_ms / 1000 == b.duration_ms / 1000,
            FieldId::FileName => a.file_name() == b.file_name(),
            FieldId::Folder => a.folder() == b.folder(),
            FieldId::FolderName => a.folder_name() == b.folder_name(),
            FieldId::Path => a.path == b.path,
            FieldId::Rating => a.rating == b.rating,
            FieldId::PlayCount => a.play_count == b.play_count,
            FieldId::SkipCount => a.skip_count == b.skip_count,
            FieldId::Bpm => a.bpm_shown() == b.bpm_shown(),
            FieldId::Key => a.key == b.key,
            FieldId::Other(name) => a.field(name) == b.field(name),
        }
    }
}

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
        assert_eq!(t.folder_name(), "B");
        assert_eq!(t.field("folder").as_deref(), Some("C:\\Music\\A\\B"));
        assert_eq!(t.field("foldername").as_deref(), Some("B"));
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
        assert_eq!(r.title_or_file_name(), "https://stream.example/live");
        let dotless = TrackInfo {
            path: "C:\\Music\\.hidden".into(),
            ..Default::default()
        };
        assert_eq!(dotless.display_title(), ".hidden");
    }

    #[test]
    fn same_fields_mean_same_values() {
        let names = [
            "title",
            "artist",
            "album artist",
            "albumartist",
            "album",
            "date",
            "year",
            "genre",
            "comment",
            "tracknumber",
            "track",
            "totaltracks",
            "discnumber",
            "disc",
            "totaldiscs",
            "codec",
            "bitrate",
            "samplerate",
            "channels",
            "length",
            "duration",
            "filename",
            "path",
            "rating",
            "playcount",
            "composer",
            "bpm",
            "key",
            "",
        ];
        let base = TrackInfo {
            path: "C:\\M\\A\\01 One.flac".into(),
            title: "One".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            date: "2001".into(),
            genre: "Rock".into(),
            comment: "c".into(),
            track_no: 1,
            track_total: 9,
            disc_no: 1,
            disc_total: 2,
            duration_ms: 61_500,
            codec: "FLAC".into(),
            bitrate: 900,
            samplerate: 44_100,
            channels: 2,
            rating: 3,
            play_count: 4,
            ..Default::default()
        };
        // Each variant changes something; `same` may only say yes for equal values.
        let variants = [
            base.clone(),
            TrackInfo {
                title: String::new(),
                ..base.clone()
            },
            TrackInfo {
                path: "C:\\M\\B\\01 One.flac".into(),
                ..base.clone()
            },
            TrackInfo {
                path: "C:\\M\\A\\02 Two.mp3".into(),
                title: String::new(),
                ..base.clone()
            },
            TrackInfo {
                album_artist: "Artist".into(),
                ..base.clone()
            },
            TrackInfo {
                album_artist: "Other".into(),
                ..base.clone()
            },
            TrackInfo {
                artist: "Other".into(),
                ..base.clone()
            },
            TrackInfo {
                duration_ms: 61_999,
                ..base.clone()
            },
            TrackInfo {
                bpm: Some(127.6),
                key: "Am".into(),
                ..base.clone()
            },
            TrackInfo {
                bpm: Some(128.4),
                key: "8A?".into(),
                ..base.clone()
            },
            TrackInfo {
                duration_ms: 62_000,
                ..base.clone()
            },
            TrackInfo {
                track_no: 2,
                disc_no: 0,
                rating: 0,
                play_count: 0,
                ..base.clone()
            },
            TrackInfo {
                codec: "MP3".into(),
                bitrate: 320,
                samplerate: 48_000,
                channels: 1,
                ..base.clone()
            },
            TrackInfo {
                date: String::new(),
                genre: " ".into(),
                comment: String::new(),
                ..base.clone()
            },
            TrackInfo {
                composer: "Bach; Handel".into(),
                ..base.clone()
            },
        ];
        for name in names {
            let id = FieldId::of(name);
            for a in &variants {
                for b in &variants {
                    assert_eq!(id.same(a, b), a.field(name) == b.field(name), "{name}");
                }
            }
        }
        assert_eq!(FieldId::of("composer"), FieldId::Composer);
        assert_eq!(FieldId::of("conductor"), FieldId::Other("conductor".into()));
        assert_eq!(
            variants[14].field("composer").as_deref(),
            Some("Bach; Handel")
        );
        assert_eq!(base.field("composer"), None);
        assert_eq!(variants[8].field("bpm").as_deref(), Some("128"));
        assert_eq!(variants[8].field("bpm_exact").as_deref(), Some("127.6"));
        assert_eq!(variants[8].field("key_camelot").as_deref(), Some("8A"));
        assert_eq!(variants[8].field("key_openkey").as_deref(), Some("1m"));
        assert_eq!(variants[9].field("key").as_deref(), Some("8A?"));
        assert_eq!(variants[9].field("key_camelot"), None);
        assert_eq!(base.field("bpm"), None);
    }

    /// Faz 46: true peak and loudness range as the columns and formats show them.
    #[test]
    fn loudness_fields() {
        let t = TrackInfo {
            true_peak: Some(0.483),
            lra: Some(6.43),
            album_true_peak: Some(-1.2),
            album_lra: Some(9.0),
            ..Default::default()
        };
        assert_eq!(t.field("true_peak").as_deref(), Some("+0.48 dBTP"));
        assert_eq!(t.field("true peak").as_deref(), Some("+0.48 dBTP"));
        assert_eq!(t.field("lra").as_deref(), Some("6.4 LU"));
        assert_eq!(t.field("album_true_peak").as_deref(), Some("-1.20 dBTP"));
        assert_eq!(t.field("album lra").as_deref(), Some("9.0 LU"));
        assert_eq!(TrackInfo::default().field("lra"), None);
    }
}

//! Demo fixture (Ek A): five albums / 46 virtual tracks, four playlists, the extra
//! library albums of the B tree and the abstract cover art. Used by `--fixture demo`
//! and the snapshot mode; no files are touched.

use crate::geom::Color;
use crate::library::store::TrackStore;
use crate::library::track::TrackInfo;
use crate::playlist::model::Playlist;

/// Abstract cover drawn in a 100×100 view box (Ek A).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct CoverSpec {
    pub bg: Color,
    pub circle: (f32, f32, f32, Color),
    pub band: (f32, f32, f32, f32, Color),
    pub line: (f32, f32, f32, f32, Color),
}

pub struct AlbumSpec {
    pub album_artist: &'static str,
    pub album: &'static str,
    pub year: u32,
    pub genre: &'static str,
    pub codec: &'static str,
    pub kbps: u32,
    pub hz: u32,
    pub bits: u16,
    pub cover: Option<CoverSpec>,
    pub tracks: &'static [(&'static str, u32)],
}

const fn c(hex: u32) -> Color {
    Color::hex(hex)
}

pub const ALBUMS: [AlbumSpec; 5] = [
    AlbumSpec {
        album_artist: "Northern Static",
        album: "Low Tide Radio",
        year: 2019,
        genre: "Indie Rock",
        codec: "FLAC",
        kbps: 1411,
        hz: 44100,
        bits: 16,
        cover: Some(CoverSpec {
            bg: c(0x22394A),
            circle: (50.0, 56.0, 22.0, c(0xE2B866)),
            band: (0.0, 62.0, 100.0, 38.0, c(0x182A38)),
            line: (0.0, 62.0, 100.0, 1.5, c(0x3C5A70)),
        }),
        tracks: &[
            ("Harbour Lights", 296),
            ("Static Bloom", 221),
            ("Paper Boats", 252),
            ("Undertow", 303),
            ("Long Wave", 208),
            ("Fog Signal", 287),
            ("Lighthouse Keeper", 235),
            ("Saltwater Hymn", 260),
            ("Weather Report", 197),
            ("Low Tide Radio", 362),
        ],
    },
    AlbumSpec {
        album_artist: "Mara Velden",
        album: "Glass Orchard",
        year: 2021,
        genre: "Dream Pop",
        codec: "FLAC",
        kbps: 2116,
        hz: 96000,
        bits: 24,
        cover: Some(CoverSpec {
            bg: c(0xD8E2D0),
            circle: (36.0, 42.0, 20.0, c(0x8FB08A)),
            band: (58.0, 18.0, 26.0, 64.0, c(0x3F5E4A)),
            line: (10.0, 86.0, 80.0, 2.0, c(0x3F5E4A)),
        }),
        tracks: &[
            ("Cold Fruit", 228),
            ("Orchard Gate", 245),
            ("Mirror Season", 216),
            ("Thin Branches", 269),
            ("Glasshouse", 311),
            ("Late Pollen", 202),
            ("Frost Line", 254),
            ("Quiet Harvest", 238),
            ("Glass Orchard", 400),
        ],
    },
    AlbumSpec {
        album_artist: "The Quiet Engines",
        album: "Signal Path",
        year: 2016,
        genre: "Post-Rock",
        codec: "MP3",
        kbps: 320,
        hz: 44100,
        bits: 0,
        cover: Some(CoverSpec {
            bg: c(0x1C1C1C),
            circle: (72.0, 28.0, 9.0, c(0xE0583F)),
            band: (0.0, 50.0, 100.0, 3.0, c(0xE6E6E6)),
            line: (0.0, 58.0, 100.0, 1.0, c(0x6A6A6A)),
        }),
        tracks: &[
            ("Ignition", 134),
            ("Carrier Wave", 337),
            ("Relay", 288),
            ("Copper Lines", 372),
            ("Interference", 239),
            ("Dead Air", 106),
            ("Phase Shift", 441),
            ("Ground Loop", 273),
            ("Feedback Season", 305),
            ("Low Frequency", 224),
            ("Signal Path", 498),
        ],
    },
    AlbumSpec {
        album_artist: "Ilse Corva",
        album: "Paper Satellites",
        year: 2023,
        genre: "Electronic",
        codec: "FLAC",
        kbps: 1036,
        hz: 48000,
        bits: 24,
        cover: Some(CoverSpec {
            bg: c(0xEEE6D8),
            circle: (50.0, 48.0, 28.0, c(0x2E4A78)),
            band: (14.0, 46.0, 72.0, 5.0, c(0xEEE6D8)),
            line: (64.0, 20.0, 6.0, 6.0, c(0xC2553A)),
        }),
        tracks: &[
            ("Launch Window", 212),
            ("Paper Satellites", 258),
            ("Orbit Decay", 306),
            ("Night Shift Telemetry", 281),
            ("Mission Garden", 233),
            ("Apogee", 267),
            ("Soft Landing", 219),
            ("Afterglow Protocol", 375),
        ],
    },
    AlbumSpec {
        album_artist: "Halvard Trio",
        album: "Winter Sessions",
        year: 2014,
        genre: "Jazz",
        codec: "AAC",
        kbps: 256,
        hz: 44100,
        bits: 0,
        cover: Some(CoverSpec {
            bg: c(0x8EA4B3),
            circle: (28.0, 26.0, 7.0, c(0xF7F8F9)),
            band: (0.0, 64.0, 100.0, 36.0, c(0xEEF1F3)),
            line: (0.0, 64.0, 100.0, 1.5, c(0x6F8796)),
        }),
        tracks: &[
            ("First Snow", 342),
            ("Kitchen Window", 378),
            ("Slow Thaw", 295),
            ("Blue Hour", 424),
            ("Woodsmoke", 327),
            ("Black Ice Waltz", 276),
            ("Lantern", 411),
            ("Coda for February", 238),
        ],
    },
];

/// Library-only albums of the B tree (Ek A): (artist, album, year).
pub const EXTRA_ALBUMS: [(&str, &str, u32); 11] = [
    ("Aster Lane", "Porch Light", 2017),
    ("Aster Lane", "Small Hours", 2020),
    ("Halvard Trio", "Live at Nordlys", 2017),
    ("Ilse Corva", "Telemetry EP", 2020),
    ("Kestrel & Vane", "Field Recordings", 2018),
    ("Mara Velden", "Undergrowth", 2018),
    ("Northern Static", "Coastline Demos", 2016),
    ("Odd Meridian", "Quiet Machines", 2022),
    ("Sela Moor", "North Facing", 2019),
    ("Sela Moor", "Tidewater", 2015),
    ("The Quiet Engines", "Cold Start", 2012),
];

/// Tracks per library-only album (titles are generic: Ek A lists only albums).
pub const EXTRA_TRACKS: u32 = 6;

pub const LYRICS_HARBOUR_LIGHTS: &str = "[ar:Northern Static]
[ti:Harbour Lights]
[al:Low Tide Radio]
[00:12.00]Salt on the window, the kettle\u{2019}s low hum
[00:19.00]counting the ferries that never quite come
[00:27.00]the radio crackles a coastline away
[00:34.00]somebody\u{2019}s weather, somebody\u{2019}s day
[00:52.00]Harbour lights, harbour lights
[00:58.00]keep the long night company
[01:05.00]I\u{2019}ve been leaving every night
[01:11.00]but the tide keeps finding me
[01:24.00]Rope on the bollard, a gull on the rail
[01:31.00]postcards I write but I never mail
[01:39.00]the late forecast reads like a prayer
[01:46.00]Dogger and Fisher, nobody there
[01:58.00]Harbour lights, harbour lights
[02:04.00]keep the long night company
[02:11.00]I\u{2019}ve been leaving every night
[02:17.00]but the tide keeps finding me
[02:40.00]And if the fog comes in for good
[02:47.00]I\u{2019}ll learn the foghorn\u{2019}s name
[02:55.00]and answer every time it calls
[03:02.00]in a voice that sounds the same
[03:30.00]Harbour lights, harbour lights
[03:36.00]keep the long night company
[03:43.00]I\u{2019}ve been leaving every night
[03:49.00]but the tide keeps finding me
[04:20.00](salt on the window)
[04:31.00](the kettle\u{2019}s low hum)
";

/// The demo's lyrics: Ek B's `Harbour Lights.lrc` for Harbour Lights, none for
/// the other tracks.
pub fn demo_lyrics(t: &crate::library::track::TrackInfo) -> Option<&'static str> {
    (t.title == "Harbour Lights" && t.artist == "Northern Static").then_some(LYRICS_HARBOUR_LIGHTS)
}

pub const MUSIC_ROOT: &str = "C:\\Music";

fn ext(codec: &str) -> &'static str {
    match codec {
        "MP3" => "mp3",
        "AAC" => "m4a",
        _ => "flac",
    }
}

/// Stable art key of an album, as in the art cache file name (§12).
pub fn art_key(album_artist: &str, album: &str) -> u64 {
    crate::art::cache::key(album_artist, album)
}

/// Cover spec for an art key, if it belongs to a fixture album.
pub fn cover_for(key: u64) -> Option<CoverSpec> {
    ALBUMS
        .iter()
        .find(|a| art_key(a.album_artist, a.album) == key)
        .and_then(|a| a.cover)
}

/// The B library tree of the demo (Ek A): 9 artists, 16 albums; Northern
/// Static and Mara Velden open, Low Tide Radio selected.
pub fn demo_tree(
    store: &TrackStore,
    view: crate::library::tree::View,
) -> crate::library::tree::Tree {
    use crate::library::tree::{entries_from, Tree};
    let tracks: Vec<&TrackInfo> = store.iter().map(|t| t.as_ref()).collect();
    let entries = entries_from(view, &tracks, &[MUSIC_ROOT.to_string()]);
    let mut tree = Tree::new(view, &entries, &[]);
    if view == crate::library::tree::View::ArtistAlbum {
        tree.reveal(&["Northern Static"], false);
        tree.reveal(&["Mara Velden"], false);
        tree.reveal(&["Northern Static", "Low Tide Radio"], true);
    }
    tree
}

pub struct Demo {
    pub store: TrackStore,
    pub playlists: Vec<Playlist>,
    /// Ids of the five playlist albums' tracks, album by album.
    pub album_tracks: Vec<Vec<u32>>,
    pub playing: u32,
    pub playing_pos_ms: u64,
    pub selected: u32,
    pub volume_db: f32,
}

pub fn build() -> Demo {
    let mut store = TrackStore::new();
    let mut album_tracks = Vec::new();
    let added = 1_700_000_000;
    for a in ALBUMS.iter() {
        let mut ids = Vec::new();
        let total = a.tracks.len() as u32;
        for (i, (title, secs)) in a.tracks.iter().enumerate() {
            let no = i as u32 + 1;
            let path = format!(
                "{MUSIC_ROOT}\\{}\\{}\\{:02} {}.{}",
                a.album_artist,
                a.album,
                no,
                title,
                ext(a.codec)
            );
            let duration_ms = *secs as u64 * 1000;
            let size = a.kbps as u64 * 1000 / 8 * *secs as u64;
            let id = store.upsert(TrackInfo {
                path,
                title: title.to_string(),
                artist: a.album_artist.to_string(),
                album_artist: a.album_artist.to_string(),
                album: a.album.to_string(),
                date: a.year.to_string(),
                genre: a.genre.to_string(),
                track_no: no,
                track_total: total,
                disc_no: 1,
                disc_total: 1,
                duration_ms,
                codec: a.codec.to_string(),
                bitrate: a.kbps,
                samplerate: a.hz,
                channels: 2,
                bits: a.bits,
                lossless: a.codec == "FLAC",
                size,
                mtime: added,
                added,
                has_art: a.cover.is_some(),
                art_key: art_key(a.album_artist, a.album),
                ..Default::default()
            });
            ids.push(id);
        }
        album_tracks.push(ids);
    }
    for (artist, album, year) in EXTRA_ALBUMS.iter() {
        for no in 1..=EXTRA_TRACKS {
            store.upsert(TrackInfo {
                path: format!("{MUSIC_ROOT}\\{artist}\\{album}\\{no:02} Track {no}.flac"),
                title: format!("Track {no}"),
                artist: artist.to_string(),
                album_artist: artist.to_string(),
                album: album.to_string(),
                date: year.to_string(),
                track_no: no,
                track_total: EXTRA_TRACKS,
                duration_ms: 180_000 + no as u64 * 7_000,
                codec: "FLAC".into(),
                bitrate: 1411,
                samplerate: 44100,
                channels: 2,
                bits: 16,
                lossless: true,
                added,
                art_key: art_key(artist, album),
                ..Default::default()
            });
        }
    }
    let all: Vec<u32> = album_tracks.iter().flatten().copied().collect();
    let late: Vec<u32> = album_tracks
        .get(1)
        .into_iter()
        .chain(album_tracks.get(4))
        .flatten()
        .copied()
        .collect();
    let jazz: Vec<u32> = album_tracks.get(4).cloned().unwrap_or_default();
    let mut default = Playlist::with_items("Default", all);
    let selected = album_tracks
        .first()
        .and_then(|a| a.get(2))
        .copied()
        .unwrap_or(0);
    let playing = album_tracks
        .first()
        .and_then(|a| a.first())
        .copied()
        .unwrap_or(0);
    if let Some(i) = default.items.iter().position(|&id| id == selected) {
        default.click(i);
    }
    let mut playlists = vec![
        default,
        Playlist::with_items("Late Night", late),
        Playlist::with_items("Jazz", jazz),
        Playlist::new("New Playlist"),
    ];
    for (i, p) in playlists.iter_mut().enumerate() {
        p.file_id = i as u32 + 1;
        p.dirty = false;
    }
    Demo {
        store,
        playlists,
        album_tracks,
        playing,
        playing_pos_ms: 83_000,
        selected,
        volume_db: -2.9,
    }
}

/// Demo radio stations (`--dialog radio`, §14.2): fictional names and
/// `example.com` URLs, ordered by clicks (the Top clicks answer). Signal Garden
/// is an HLS stream; Orchard Gate Folk has no homepage.
pub fn demo_stations() -> Vec<crate::radio::browser::Station> {
    // name | country | tags | codec | kbit/s | votes | clicks [| hls | no-homepage]
    const STATIONS: [&str; 12] = [
        "Lantern Coast Radio|GB|ambient,chillout,downtempo|MP3|128|4210|9876",
        "Velvet Static 88|NL|indie,alternative,rock|AAC|192|3105|8540",
        "Northbound Jazz Lounge|US|jazz,lounge,smooth jazz|MP3|320|2988|7932",
        "Copperline Classics|DE|classical,orchestral,opera|OGG|256|2410|6611",
        "Glasshouse Ambient|NO|ambient,drone,space|AAC|96|1877|5480",
        "Tidewater Talk|IE|news,talk,local|MP3|64|1210|4902",
        "Signal Garden|SE|electronic,house,techno|AAC|0|1560|4377|hls",
        "Paper Satellite Radio|CA|pop,80s,90s|MP3|192|998|3864",
        "Orchard Gate Folk|FR|folk,acoustic,singer-songwriter|MP3|128|845|3120|no-homepage",
        "Midnight Ferry Blues|AU|blues,soul|AAC+|64|702|2741",
        "Low Tide Beats|JP|lofi,hip-hop,chill|OGG|160|1344|2205",
        "Quiet Engine Radio|TR|rock,classic rock|MP3|256|512|1980",
    ];
    STATIONS
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let f: Vec<&str> = row.split('|').collect();
            let field = |k: usize| f.get(k).copied().unwrap_or_default();
            let num = |k: usize| field(k).parse::<i64>().unwrap_or(0);
            let hls = f.contains(&"hls");
            let slug = field(0).to_ascii_lowercase().replace(' ', "-");
            let url = format!("https://stream.example.com/{slug}");
            crate::radio::browser::Station {
                uuid: format!("00000000-0000-4000-8000-{:012}", i + 1),
                name: field(0).to_string(),
                url_resolved: if hls {
                    format!("{url}/playlist.m3u8")
                } else {
                    format!("{url}/live")
                },
                url,
                homepage: if f.contains(&"no-homepage") {
                    String::new()
                } else {
                    format!("https://example.com/{slug}")
                },
                tags: field(2).to_string(),
                countrycode: field(1).to_string(),
                language: String::new(),
                codec: field(3).to_string(),
                bitrate: u32::try_from(num(4)).unwrap_or(0),
                votes: num(5),
                clickcount: num(6),
                hls,
                lastcheckok: true,
            }
        })
        .collect()
}

/// Favourites of the demo stations (Lantern Coast Radio, Copperline Classics).
pub const DEMO_RADIO_FAVORITES: [&str; 2] = [
    "00000000-0000-4000-8000-000000000001",
    "00000000-0000-4000-8000-000000000004",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_total() {
        let d = build();
        let def = &d.playlists[0];
        assert_eq!(def.len(), 46);
        let total: u64 = def
            .items
            .iter()
            .filter_map(|id| d.store.get(*id))
            .map(|t| t.duration_ms)
            .sum();
        // Ek A: Default 46 tracks, 3:37:23.
        assert_eq!(total / 1000, 3 * 3600 + 37 * 60 + 23);
        assert_eq!(d.playlists[1].len(), 9 + 8);
        assert_eq!(d.playlists[2].len(), 8);
        assert!(d.playlists[3].is_empty());
        assert_eq!(def.selected(), vec![2]);
        let artists: std::collections::BTreeSet<_> =
            d.store.iter().map(|t| t.album_artist.clone()).collect();
        assert_eq!(artists.len(), 9);
        let albums: std::collections::BTreeSet<_> = d
            .store
            .iter()
            .map(|t| (t.album_artist.clone(), t.album.clone()))
            .collect();
        assert_eq!(albums.len(), 16);
    }

    #[test]
    fn demo_radio_stations() {
        let v = demo_stations();
        assert_eq!(v.len(), 12);
        assert!(v.windows(2).all(|w| w[0].clickcount > w[1].clickcount));
        assert_eq!(v.iter().filter(|s| s.hls).count(), 1);
        assert!(v
            .iter()
            .all(|s| s.stream_url().starts_with("https://stream.example.com/")));
        for f in DEMO_RADIO_FAVORITES {
            assert!(v.iter().any(|s| s.uuid == f), "{f}");
        }
    }
}

//! MusicBrainz release search, lookup, track matching and tag proposals for the bulk
//! tag editor (`tags::musicbrainz`): realistic `fmt=json` responses (single disc,
//! multi-disc with missing lengths, various artists with per-track credits, search
//! results with placeholders), URL building and escaping, HTTP error mapping, request
//! pacing, matching with shuffled, missing, bonus and wrongly tagged tracks, and the
//! proposed tags written through the real tag writer. No network: `MockHttp` only.

use std::borrow::Cow;
use std::fs::File;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use lofty::config::ParseOptions;
use lofty::file::AudioFile;
use lofty::id3::v2::Frame;
use lofty::mp4::{AtomIdent, Mp4File};
use lofty::mpeg::MpegFile;
use lorem::audio::fixtures::{self, sweep, Pcm};
use lorem::library::track::TrackInfo;
use lorem::net::http::{MockHttp, NetError};
use lorem::net::limit::{ManualClock, RateLimiter};
use lorem::tags::fields;
use lorem::tags::musicbrainz::{
    self as mb, LocalTrack, MbError, MediumInfo, Release, ReleaseCandidate,
};
use lorem::tags::write::{self, Edit};

const SEC: Duration = Duration::from_secs(1);
const SEARCH_PREFIX: &str = "https://musicbrainz.org/ws/2/release/?query=";

const SINGLE_ID: &str = "5f6c2a3e-8b1d-4c9a-9e2f-1a7b3c5d7e90";
const DELUXE_ID: &str = "0b8e4d2c-7a61-4f3e-b9d5-2c4e6a8f0b13";
const BOOTLEG_ID: &str = "8c0e2a4b-6d1f-4b3a-9c5e-7f9a1b3c5d7e";
const PROMO_ID: &str = "2d4f6a8c-0e1b-4c3d-9e5f-7a9b1c3d5e7f";
const VA_RELEASE_ID: &str = "c3a1e5f7-2b4d-4e6f-8a0c-1d3f5b7e9a24";
const GROUP_ID: &str = "7d2e9f41-3c5a-4b8e-a6d0-9f1b3e5c7a82";
const VA_GROUP_ID: &str = "4b6d8f0a-2c3e-4a5b-9c7d-8e9f0a1b2c3d";
const NORTHERN_STATIC: &str = "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b";
const HALVARD_TRIO: &str = "6e8a0c2d-4f1b-4d3e-a5c7-1b3d5f7a9c06";
const MARA_VELDEN: &str = "9a1c3e5f-7b2d-4f6a-8c0e-3b5d7f9a1c2e";
const VARIOUS_ARTISTS: &str = "89ad4ac3-39f7-470e-963a-56509c546377";

/// `GET /ws/2/release/5f6c…?inc=recordings+artist-credits+labels+release-groups+media+genres+isrcs&fmt=json`.
const RELEASE_SINGLE: &str = r#"{
  "id": "5f6c2a3e-8b1d-4c9a-9e2f-1a7b3c5d7e90",
  "title": "Low Tide Radio",
  "status": "Official",
  "status-id": "4e304316-386d-3409-af2e-78857eec5cfe",
  "quality": "normal",
  "disambiguation": "",
  "packaging": "Jewel Case",
  "packaging-id": "ec27701a-4a22-37f4-bfac-6616e0f9750a",
  "date": "2009-03-16",
  "country": "GB",
  "release-events": [
    {"date": "2009-03-16", "area": {"id": "8a754a16-0027-3a29-b6d7-2b40ea0481ed", "name": "United Kingdom", "sort-name": "United Kingdom", "disambiguation": "", "type": null, "type-id": null, "iso-3166-1-codes": ["GB"]}}
  ],
  "barcode": "5051234567890",
  "asin": null,
  "text-representation": {"language": "eng", "script": "Latn"},
  "cover-art-archive": {"artwork": true, "count": 2, "front": true, "back": true, "darkened": false},
  "artist-credit": [
    {"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static", "type": "Group", "type-id": "e431f5f6-b5d2-343d-8b36-72607fffb74b", "disambiguation": "", "genres": [{"name": "shoegaze", "count": 2, "id": "a1b2c3d4-0000-4000-8000-000000000001", "disambiguation": ""}]}}
  ],
  "label-info": [
    {"catalog-number": "HR-012", "label": {"id": "f1e2d3c4-b5a6-4978-8a9b-0c1d2e3f4a5b", "name": "Harbour Records", "sort-name": "Harbour Records", "disambiguation": "", "label-code": null, "type": "Original Production", "type-id": "7aaa37fe-2def-3476-b359-80245850062d", "genres": []}}
  ],
  "release-group": {
    "id": "7d2e9f41-3c5a-4b8e-a6d0-9f1b3e5c7a82",
    "title": "Low Tide Radio",
    "primary-type": "Album",
    "primary-type-id": "f529b476-6e62-324f-b0aa-1f3e33d313fc",
    "secondary-types": [],
    "secondary-type-ids": [],
    "first-release-date": "2009-03-16",
    "disambiguation": "",
    "genres": [
      {"name": "shoegaze", "count": 3, "id": "a1b2c3d4-0000-4000-8000-000000000001", "disambiguation": ""},
      {"name": "dream pop", "count": 2, "id": "a1b2c3d4-0000-4000-8000-000000000002", "disambiguation": ""}
    ]
  },
  "genres": [
    {"name": "dream pop", "count": 2, "id": "a1b2c3d4-0000-4000-8000-000000000002", "disambiguation": ""}
  ],
  "media": [
    {
      "position": 1, "title": "", "format": "CD", "format-id": "9712d52a-4509-3d4b-a1a2-67c88c643e31",
      "track-count": 6, "track-offset": 0,
      "tracks": [
        {"id": "b1c3e5a7-0001-4d2f-8e6a-1c3e5a7b9d01", "number": "1", "position": 1, "title": "Harbour Lights", "length": 296000,
         "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
         "recording": {"id": "d2e4f6a8-0001-4b3c-9d5e-2f4a6c8e0b01", "title": "Harbour Lights", "length": 296000, "video": false, "disambiguation": "", "first-release-date": "2009-03-16", "isrcs": ["GBXYZ0900001"],
                       "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}]}},
        {"id": "b1c3e5a7-0002-4d2f-8e6a-1c3e5a7b9d02", "number": "2", "position": 2, "title": "Paper Satellites", "length": 241133,
         "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
         "recording": {"id": "d2e4f6a8-0002-4b3c-9d5e-2f4a6c8e0b02", "title": "Paper Satellites", "length": 241133, "video": false, "disambiguation": "", "first-release-date": "2009-03-16", "isrcs": ["GBXYZ0900002"],
                       "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}]}},
        {"id": "b1c3e5a7-0003-4d2f-8e6a-1c3e5a7b9d03", "number": "3", "position": 3, "title": "Salt in the Wiring", "length": 318400,
         "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
         "recording": {"id": "d2e4f6a8-0003-4b3c-9d5e-2f4a6c8e0b03", "title": "Salt in the Wiring", "length": 318400, "video": false, "disambiguation": "", "first-release-date": "2009-03-16", "isrcs": ["GBXYZ0900003"],
                       "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}]}},
        {"id": "b1c3e5a7-0004-4d2f-8e6a-1c3e5a7b9d04", "number": "4", "position": 4, "title": "Night Ferry", "length": 205960,
         "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
         "recording": {"id": "d2e4f6a8-0004-4b3c-9d5e-2f4a6c8e0b04", "title": "Night Ferry", "length": 205960, "video": false, "disambiguation": "", "first-release-date": "2009-03-16", "isrcs": ["GBXYZ0900004"],
                       "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}]}},
        {"id": "b1c3e5a7-0005-4d2f-8e6a-1c3e5a7b9d05", "number": "5", "position": 5, "title": "Coastline (Interlude)", "length": 72000,
         "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
         "recording": {"id": "d2e4f6a8-0005-4b3c-9d5e-2f4a6c8e0b05", "title": "Coastline (interlude)", "length": 72000, "video": false, "disambiguation": "", "first-release-date": "2009-03-16", "isrcs": [],
                       "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}]}},
        {"id": "b1c3e5a7-0006-4d2f-8e6a-1c3e5a7b9d06", "number": "6", "position": 6, "title": "Low Tide Radio", "length": 367213,
         "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
         "recording": {"id": "d2e4f6a8-0006-4b3c-9d5e-2f4a6c8e0b06", "title": "Low Tide Radio", "length": 367213, "video": false, "disambiguation": "", "first-release-date": "2009-03-16", "isrcs": ["GBXYZ0900006"],
                       "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}]}}
      ]
    }
  ]
}"#;

/// Two CDs (listed bonus disc first, to check the ordering), no genres on the release
/// or its group (the artist's are used), two labels, and bonus tracks whose lengths
/// are missing on the track, or on both the track and its recording.
const RELEASE_DELUXE: &str = r#"{
  "id": "0b8e4d2c-7a61-4f3e-b9d5-2c4e6a8f0b13",
  "title": "Low Tide Radio (Deluxe Edition)",
  "status": "Official",
  "quality": "normal",
  "disambiguation": "10th anniversary",
  "date": "2019-05-03",
  "country": "XE",
  "barcode": "5051234567999",
  "text-representation": {"language": "eng", "script": "Latn"},
  "artist-credit": [
    {"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static", "type": "Group", "disambiguation": "", "genres": [{"name": "shoegaze", "count": 2, "id": "a1b2c3d4-0000-4000-8000-000000000001", "disambiguation": ""}]}}
  ],
  "label-info": [
    {"catalog-number": "HR-012D", "label": {"id": "f1e2d3c4-b5a6-4978-8a9b-0c1d2e3f4a5b", "name": "Harbour Records", "sort-name": "Harbour Records", "disambiguation": ""}},
    {"catalog-number": "TWM 2019-07", "label": {"id": "a9b8c7d6-e5f4-4a3b-9c2d-1e0f9a8b7c6d", "name": "Tidewater Music", "sort-name": "Tidewater Music", "disambiguation": ""}}
  ],
  "release-group": {
    "id": "7d2e9f41-3c5a-4b8e-a6d0-9f1b3e5c7a82", "title": "Low Tide Radio", "primary-type": "Album", "secondary-types": [],
    "first-release-date": "2009-03-16", "disambiguation": "", "genres": []
  },
  "genres": [],
  "media": [
    {
      "position": 2, "title": "Bonus Disc", "format": "CD", "track-count": 3, "track-offset": 0,
      "tracks": [
        {"id": "b1c3e5a7-0201-4d2f-8e6a-1c3e5a7b9d21", "number": "1", "position": 1, "title": "Harbour Lights (Demo)", "length": null,
         "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
         "recording": {"id": "d2e4f6a8-0007-4b3c-9d5e-2f4a6c8e0b07", "title": "Harbour Lights (demo)", "length": 301000, "video": false, "disambiguation": "demo", "first-release-date": "2019-05-03", "isrcs": [],
                       "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}]}},
        {"id": "b1c3e5a7-0202-4d2f-8e6a-1c3e5a7b9d22", "number": "2", "position": 2, "title": "Night Ferry (Live at the Pier)", "length": null,
         "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
         "recording": {"id": "d2e4f6a8-0008-4b3c-9d5e-2f4a6c8e0b08", "title": "Night Ferry", "length": null, "video": false, "disambiguation": "live, 2018-08-11: The Pier", "first-release-date": "2019-05-03", "isrcs": [],
                       "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}]}},
        {"id": "b1c3e5a7-0203-4d2f-8e6a-1c3e5a7b9d23", "number": "3", "position": 3, "title": "Lantern Song", "length": 188000,
         "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
         "recording": {"id": "d2e4f6a8-0009-4b3c-9d5e-2f4a6c8e0b09", "title": "Lantern Song", "length": 188000, "video": false, "disambiguation": "", "first-release-date": "2019-05-03", "isrcs": [],
                       "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}]}}
      ]
    },
    {
      "position": 1, "title": "", "format": "CD", "track-count": 6, "track-offset": 0,
      "tracks": [
        {"id": "b1c3e5a7-0101-4d2f-8e6a-1c3e5a7b9d11", "number": "1", "position": 1, "title": "Harbour Lights", "length": 296000,
         "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
         "recording": {"id": "d2e4f6a8-0001-4b3c-9d5e-2f4a6c8e0b01", "title": "Harbour Lights", "length": 296000, "video": false, "isrcs": ["GBXYZ0900001"]}},
        {"id": "b1c3e5a7-0102-4d2f-8e6a-1c3e5a7b9d12", "number": "2", "position": 2, "title": "Paper Satellites", "length": 241133,
         "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
         "recording": {"id": "d2e4f6a8-0002-4b3c-9d5e-2f4a6c8e0b02", "title": "Paper Satellites", "length": 241133, "video": false, "isrcs": ["GBXYZ0900002"]}},
        {"id": "b1c3e5a7-0103-4d2f-8e6a-1c3e5a7b9d13", "number": "3", "position": 3, "title": "Salt in the Wiring", "length": 318400,
         "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
         "recording": {"id": "d2e4f6a8-0003-4b3c-9d5e-2f4a6c8e0b03", "title": "Salt in the Wiring", "length": 318400, "video": false, "isrcs": ["GBXYZ0900003"]}},
        {"id": "b1c3e5a7-0104-4d2f-8e6a-1c3e5a7b9d14", "number": "4", "position": 4, "title": "Night Ferry", "length": 205960,
         "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
         "recording": {"id": "d2e4f6a8-0004-4b3c-9d5e-2f4a6c8e0b04", "title": "Night Ferry", "length": 205960, "video": false, "isrcs": ["GBXYZ0900004"]}},
        {"id": "b1c3e5a7-0105-4d2f-8e6a-1c3e5a7b9d15", "number": "5", "position": 5, "title": "Coastline (Interlude)", "length": 72000,
         "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
         "recording": {"id": "d2e4f6a8-0005-4b3c-9d5e-2f4a6c8e0b05", "title": "Coastline (interlude)", "length": 72000, "video": false, "isrcs": []}},
        {"id": "b1c3e5a7-0106-4d2f-8e6a-1c3e5a7b9d16", "number": "6", "position": 6, "title": "Low Tide Radio", "length": 367213,
         "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
         "recording": {"id": "d2e4f6a8-0006-4b3c-9d5e-2f4a6c8e0b06", "title": "Low Tide Radio", "length": 367213, "video": false, "isrcs": ["GBXYZ0900006"]}}
      ]
    }
  ]
}"#;

/// A various-artists compilation: per-track credits (one with a join phrase and a
/// credited name that differs from the artist's), a track credited only on its
/// recording, one with no credit at all, `[no label]`/`[none]` placeholders, an empty
/// barcode, no genres anywhere and a track without any length.
const RELEASE_VA: &str = r#"{
  "id": "c3a1e5f7-2b4d-4e6f-8a0c-1d3f5b7e9a24",
  "title": "Harbour Nights",
  "status": "Official",
  "quality": "normal",
  "disambiguation": "",
  "date": "2021-11-05",
  "country": "XW",
  "barcode": "",
  "artist-credit": [
    {"name": "Various Artists", "joinphrase": "", "artist": {"id": "89ad4ac3-39f7-470e-963a-56509c546377", "name": "Various Artists", "sort-name": "Various Artists", "type": "Other", "disambiguation": "add compilations to this artist", "genres": []}}
  ],
  "label-info": [
    {"catalog-number": "[none]", "label": {"id": "157afde4-4bf5-4039-8ad2-5a15acc85176", "name": "[no label]", "sort-name": "[no label]", "disambiguation": "Special purpose label – white labels, self-published releases and other “no label” releases", "label-code": null}}
  ],
  "release-group": {
    "id": "4b6d8f0a-2c3e-4a5b-9c7d-8e9f0a1b2c3d", "title": "Harbour Nights", "primary-type": "Album",
    "secondary-types": ["Compilation"], "first-release-date": "2021-11-05", "disambiguation": "", "genres": []
  },
  "genres": [],
  "media": [
    {
      "position": 1, "title": "", "format": "Digital Media", "track-count": 4, "track-offset": 0,
      "tracks": [
        {"id": "c4d6e8f0-0001-4a1b-8c2d-3e4f5a6b7c01", "number": "1", "position": 1, "title": "Glass Harbour", "length": 233000,
         "artist-credit": [{"name": "Ilse Corva", "joinphrase": "", "artist": {"id": "2c4e6a8b-0d1f-4a3c-b5e7-9d1f3a5c7e04", "name": "Ilse Corva", "sort-name": "Corva, Ilse"}}],
         "recording": {"id": "e5f7a9b1-0001-4c2d-9e3f-4a5b6c7d8e01", "title": "Glass Harbour", "length": 233000, "video": false, "isrcs": ["DEA812100101"],
                       "artist-credit": [{"name": "Ilse Corva", "joinphrase": "", "artist": {"id": "2c4e6a8b-0d1f-4a3c-b5e7-9d1f3a5c7e04", "name": "Ilse Corva", "sort-name": "Corva, Ilse"}}]}},
        {"id": "c4d6e8f0-0002-4a1b-8c2d-3e4f5a6b7c02", "number": "2", "position": 2, "title": "Undertow", "length": 276500,
         "artist-credit": [
           {"name": "Halvard Trio", "joinphrase": " feat. ", "artist": {"id": "6e8a0c2d-4f1b-4d3e-a5c7-1b3d5f7a9c06", "name": "Halvard Trio", "sort-name": "Halvard Trio"}},
           {"name": "Mara V.", "joinphrase": "", "artist": {"id": "9a1c3e5f-7b2d-4f6a-8c0e-3b5d7f9a1c2e", "name": "Mara Velden", "sort-name": "Velden, Mara"}}
         ],
         "recording": {"id": "e5f7a9b1-0002-4c2d-9e3f-4a5b6c7d8e02", "title": "Undertow", "length": 276000, "video": false, "isrcs": ["NOX812100202", "NOX812100299"],
                       "artist-credit": [
                         {"name": "Halvard Trio", "joinphrase": " feat. ", "artist": {"id": "6e8a0c2d-4f1b-4d3e-a5c7-1b3d5f7a9c06", "name": "Halvard Trio", "sort-name": "Halvard Trio"}},
                         {"name": "Mara Velden", "joinphrase": "", "artist": {"id": "9a1c3e5f-7b2d-4f6a-8c0e-3b5d7f9a1c2e", "name": "Mara Velden", "sort-name": "Velden, Mara"}}
                       ]}},
        {"id": "c4d6e8f0-0003-4a1b-8c2d-3e4f5a6b7c03", "number": "3", "position": 3, "title": "Paper Satellites (Radio Edit)", "length": 199000,
         "artist-credit": [],
         "recording": {"id": "e5f7a9b1-0003-4c2d-9e3f-4a5b6c7d8e03", "title": "Paper Satellites (radio edit)", "length": 199000, "video": false,
                       "artist-credit": [{"name": "Northern Static", "joinphrase": "", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}]}},
        {"id": "c4d6e8f0-0004-4a1b-8c2d-3e4f5a6b7c04", "number": "4", "position": 4, "title": "Closing Time Signal", "length": null,
         "recording": {"id": "e5f7a9b1-0004-4c2d-9e3f-4a5b6c7d8e04", "title": "Closing Time Signal", "length": null, "video": false, "isrcs": []}}
      ]
    }
  ]
}"#;

/// `GET /ws/2/release/?query=…&fmt=json&limit=25`: an official CD, a live bootleg
/// credited to two artists, the deluxe edition (string score) and a promo CD-R with
/// placeholder label and catalog number.
const SEARCH: &str = r#"{
  "created": "2026-12-13T10:15:02.317Z",
  "count": 4,
  "offset": 0,
  "releases": [
    {
      "id": "5f6c2a3e-8b1d-4c9a-9e2f-1a7b3c5d7e90",
      "score": 100,
      "status-id": "4e304316-386d-3409-af2e-78857eec5cfe",
      "packaging-id": "ec27701a-4a22-37f4-bfac-6616e0f9750a",
      "artist-credit-id": "5e7a9c1b-3d4f-3a6b-8c0d-2e4f6a8b0c1d",
      "count": 1,
      "title": "Low Tide Radio",
      "status": "Official",
      "packaging": "Jewel Case",
      "text-representation": {"language": "eng", "script": "Latn"},
      "artist-credit": [{"name": "Northern Static", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
      "release-group": {"id": "7d2e9f41-3c5a-4b8e-a6d0-9f1b3e5c7a82", "type-id": "f529b476-6e62-324f-b0aa-1f3e33d313fc", "primary-type-id": "f529b476-6e62-324f-b0aa-1f3e33d313fc", "title": "Low Tide Radio", "primary-type": "Album"},
      "date": "2009-03-16",
      "country": "GB",
      "release-events": [{"date": "2009-03-16", "area": {"id": "8a754a16-0027-3a29-b6d7-2b40ea0481ed", "name": "United Kingdom", "sort-name": "United Kingdom", "iso-3166-1-codes": ["GB"]}}],
      "barcode": "5051234567890",
      "label-info": [{"catalog-number": "HR-012", "label": {"id": "f1e2d3c4-b5a6-4978-8a9b-0c1d2e3f4a5b", "name": "Harbour Records"}}],
      "track-count": 6,
      "media": [{"id": "1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d", "format": "CD", "disc-count": 2, "track-count": 6}],
      "tags": [{"count": 1, "name": "shoegaze"}]
    },
    {
      "id": "8c0e2a4b-6d1f-4b3a-9c5e-7f9a1b3c5d7e",
      "score": 95,
      "count": 1,
      "title": "Low Tide Radio",
      "status": "Bootleg",
      "artist-credit": [
        {"name": "Northern Static", "joinphrase": " & ", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}},
        {"name": "Mara Velden", "artist": {"id": "9a1c3e5f-7b2d-4f6a-8c0e-3b5d7f9a1c2e", "name": "Mara Velden", "sort-name": "Velden, Mara"}}
      ],
      "release-group": {"id": "3f5a7c9e-1b2d-4e6f-8a0b-c2d4e6f8a0b2", "type-id": "f529b476-6e62-324f-b0aa-1f3e33d313fc", "primary-type-id": "f529b476-6e62-324f-b0aa-1f3e33d313fc", "title": "Low Tide Radio", "primary-type": "Album", "secondary-type-ids": ["6fd474e2-6b58-3102-9d17-d6f7eb7da0a0"], "secondary-types": ["Live"]},
      "date": "2010",
      "country": "XW",
      "track-count": 5,
      "media": [{"format": "Digital Media", "disc-count": 0, "track-count": 5}]
    },
    {
      "id": "0b8e4d2c-7a61-4f3e-b9d5-2c4e6a8f0b13",
      "score": "93",
      "count": 1,
      "title": "Low Tide Radio (Deluxe Edition)",
      "status": "Official",
      "disambiguation": "10th anniversary",
      "artist-credit": [{"name": "Northern Static", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
      "release-group": {"id": "7d2e9f41-3c5a-4b8e-a6d0-9f1b3e5c7a82", "primary-type": "Album", "title": "Low Tide Radio"},
      "date": "2019-05-03",
      "country": "XE",
      "barcode": "5051234567999",
      "label-info": [{"catalog-number": "HR-012D", "label": {"id": "f1e2d3c4-b5a6-4978-8a9b-0c1d2e3f4a5b", "name": "Harbour Records"}}],
      "track-count": 9,
      "media": [{"format": "CD", "disc-count": 1, "track-count": 6}, {"format": "CD", "disc-count": 1, "track-count": 3}]
    },
    {
      "id": "2d4f6a8c-0e1b-4c3d-9e5f-7a9b1c3d5e7f",
      "score": 61,
      "count": 1,
      "title": "Low Tide Radio",
      "status": "Promotion",
      "artist-credit": [{"name": "Northern Static", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static", "sort-name": "Northern Static"}}],
      "release-group": {"id": "7d2e9f41-3c5a-4b8e-a6d0-9f1b3e5c7a82", "primary-type": "Album", "title": "Low Tide Radio"},
      "label-info": [{"catalog-number": "[none]", "label": {"id": "157afde4-4bf5-4039-8ad2-5a15acc85176", "name": "[no label]"}}],
      "track-count": 6,
      "media": [{"format": "CD-R", "disc-count": 0, "track-count": 6}]
    }
  ]
}"#;

const EMPTY_SEARCH: &str =
    r#"{"created": "2026-12-13T10:15:03.001Z", "count": 0, "offset": 0, "releases": []}"#;

/// Response headers of a mocked reply.
type Headers = &'static [(&'static str, &'static str)];

fn lookup_prefix(id: &str) -> String {
    format!("https://musicbrainz.org/ws/2/release/{id}?")
}

fn single() -> Release {
    mb::parse_release(RELEASE_SINGLE).expect("single-disc release")
}

fn deluxe() -> Release {
    mb::parse_release(RELEASE_DELUXE).expect("deluxe release")
}

fn various() -> Release {
    mb::parse_release(RELEASE_VA).expect("various-artists release")
}

fn local(title: &str, duration_ms: u64, disc: Option<u32>, track: Option<u32>) -> LocalTrack {
    LocalTrack {
        duration_ms,
        disc,
        track,
        title: title.to_string(),
    }
}

fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

// -- URLs ----------------------------------------------------------------------------

#[test]
fn search_and_lookup_urls() {
    assert_eq!(
        mb::search_url("Northern Static", "Low Tide Radio", Some(6)),
        "https://musicbrainz.org/ws/2/release/?query=%28release%3A%22Low%20Tide%20Radio%22%20AND%20artist%3A%22Northern%20Static%22%29%20OR%20%28release%3A%22Low%20Tide%20Radio%22%20AND%20artist%3A%22Northern%20Static%22%20AND%20%28tracks%3A6%20OR%20tracksmedium%3A6%29%29&fmt=json&limit=25"
    );
    // Lucene syntax is escaped first, then everything but unreserved characters is
    // percent-encoded (UTF-8).
    assert_eq!(
        mb::search_url("AC/DC", "Who? \"Live\" 1+1", None),
        "https://musicbrainz.org/ws/2/release/?query=release%3A%22Who%5C%3F%20%5C%22Live%5C%22%201%5C%2B1%22%20AND%20artist%3A%22AC%5C%2FDC%22&fmt=json&limit=25"
    );
    assert_eq!(
        mb::search_url(" ", "Gökyüzü", Some(0)),
        "https://musicbrainz.org/ws/2/release/?query=release%3A%22G%C3%B6ky%C3%BCz%C3%BC%22&fmt=json&limit=25"
    );
    assert_eq!(
        mb::release_url(SINGLE_ID),
        format!("https://musicbrainz.org/ws/2/release/{SINGLE_ID}?inc=recordings+artist-credits+labels+release-groups+media+genres+isrcs&fmt=json")
    );
}

// -- Search --------------------------------------------------------------------------

#[test]
fn search_parses_and_ranks_candidates() {
    let mock = MockHttp::new();
    mock.on(SEARCH_PREFIX, 200, SEARCH);
    let found =
        mb::search_releases(&mock, "Northern Static", "Low Tide Radio", Some(6)).expect("search");
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(
        reqs[0].url,
        mb::search_url("Northern Static", "Low Tide Radio", Some(6))
    );
    assert_eq!(
        reqs[0].header_value("User-Agent"),
        Some(lorem::art::lookup::user_agent().as_str())
    );
    assert_eq!(reqs[0].header_value("Accept"), Some("application/json"));

    // Scores 100/95/93/61 plus bonuses: the deluxe edition (a 6-track medium,
    // official) passes the 5-track bootleg.
    let ids: Vec<&str> = found.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, [SINGLE_ID, DELUXE_ID, BOOTLEG_ID, PROMO_ID]);
    assert_eq!(
        found[0],
        ReleaseCandidate {
            id: SINGLE_ID.into(),
            title: "Low Tide Radio".into(),
            artist: "Northern Static".into(),
            date: Some("2009-03-16".into()),
            country: Some("GB".into()),
            status: Some("Official".into()),
            disambiguation: None,
            track_count: 6,
            media: vec![MediumInfo {
                format: Some("CD".into()),
                track_count: 6,
            }],
            label: Some("Harbour Records".into()),
            catalog_number: Some("HR-012".into()),
            barcode: Some("5051234567890".into()),
            release_group_id: Some(GROUP_ID.into()),
            primary_type: Some("Album".into()),
            secondary_types: vec![],
            score: 100,
        }
    );
    let deluxe = &found[1];
    assert_eq!(deluxe.score, 93, "string score");
    assert_eq!(deluxe.disambiguation.as_deref(), Some("10th anniversary"));
    assert_eq!(
        (deluxe.track_count, deluxe.media_summary().as_str()),
        (9, "2×CD")
    );
    let bootleg = &found[2];
    assert_eq!(bootleg.artist, "Northern Static & Mara Velden");
    assert_eq!(bootleg.status.as_deref(), Some("Bootleg"));
    assert_eq!(bootleg.secondary_types, strings(&["Live"]));
    assert_eq!(bootleg.date.as_deref(), Some("2010"));
    assert_eq!(
        (bootleg.label.as_deref(), bootleg.barcode.as_deref()),
        (None, None)
    );
    assert_eq!(bootleg.media_summary(), "Digital Media");
    let promo = &found[3];
    assert_eq!(
        (promo.label.as_deref(), promo.catalog_number.as_deref()),
        (None, None),
        "placeholders are left out"
    );
    assert_eq!(
        (promo.date.as_deref(), promo.country.as_deref()),
        (None, None)
    );
    assert_eq!(promo.media_summary(), "CD-R");

    // Without a track count the bootleg and the deluxe edition tie at 105: the
    // MusicBrainz order stays.
    let found =
        mb::search_releases(&mock, "Northern Static", "Low Tide Radio", None).expect("search");
    let ids: Vec<&str> = found.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, [SINGLE_ID, BOOTLEG_ID, DELUXE_ID, PROMO_ID]);
}

#[test]
fn search_retries_without_brackets_and_track_count() {
    let mock = MockHttp::new();
    mock.on(SEARCH_PREFIX, 200, EMPTY_SEARCH);
    mock.on(SEARCH_PREFIX, 200, SEARCH);
    let album = "Low Tide Radio (Deluxe Edition)";
    let found = mb::search_releases(&mock, "Northern Static", album, Some(9)).expect("search");
    let urls: Vec<String> = mock.requests().into_iter().map(|r| r.url).collect();
    assert_eq!(
        urls,
        [
            mb::search_url("Northern Static", album, Some(9)),
            mb::search_url("Northern Static", "Low Tide Radio", None),
        ]
    );
    // The exact title and the 9 tracks put the deluxe edition first.
    let ids: Vec<&str> = found.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, [DELUXE_ID, SINGLE_ID, BOOTLEG_ID, PROMO_ID]);

    // Nothing to relax: one request, no candidates.
    let mock = MockHttp::new();
    mock.on(SEARCH_PREFIX, 200, EMPTY_SEARCH);
    let found = mb::search_releases(&mock, "Northern Static", "Unreleased", None).expect("search");
    assert!(found.is_empty());
    assert_eq!(mock.request_count(), 1);

    // A blank album is not searched at all.
    assert_eq!(
        mb::search_releases(&mock, "Northern Static", "  ", Some(3)),
        Ok(vec![])
    );
    assert_eq!(mock.request_count(), 1);
}

// -- Lookup --------------------------------------------------------------------------

#[test]
fn single_disc_release_lookup() {
    let mock = MockHttp::new();
    mock.on(&lookup_prefix(SINGLE_ID), 200, RELEASE_SINGLE);
    let link = format!(
        "https://musicbrainz.org/release/{}/recordings",
        SINGLE_ID.to_uppercase()
    );
    let release = mb::fetch_release(&mock, &link).expect("lookup");
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].url, mb::release_url(SINGLE_ID));
    assert_eq!(
        reqs[0].header_value("User-Agent"),
        Some(lorem::art::lookup::user_agent().as_str())
    );
    assert_eq!(release, single());

    assert_eq!(release.id, SINGLE_ID);
    assert_eq!(release.title, "Low Tide Radio");
    assert_eq!(release.artist, "Northern Static");
    assert_eq!(release.artist_ids, strings(&[NORTHERN_STATIC]));
    assert_eq!(release.date.as_deref(), Some("2009-03-16"));
    assert_eq!(release.country.as_deref(), Some("GB"));
    assert_eq!(release.status.as_deref(), Some("Official"));
    assert_eq!(release.barcode.as_deref(), Some("5051234567890"));
    assert_eq!(release.labels.len(), 1);
    assert_eq!(release.labels[0].name.as_deref(), Some("Harbour Records"));
    assert_eq!(release.labels[0].catalog_number.as_deref(), Some("HR-012"));
    assert_eq!(release.release_group_id.as_deref(), Some(GROUP_ID));
    assert_eq!(release.primary_type.as_deref(), Some("Album"));
    assert!(release.secondary_types.is_empty());
    assert_eq!(release.first_release_date.as_deref(), Some("2009-03-16"));
    // Release and release group votes add up: dream pop 2 + 2, shoegaze 3.
    assert_eq!(release.genres, strings(&["dream pop", "shoegaze"]));
    assert!(!release.is_various_artists());
    assert_eq!(release.track_count(), 6);

    let medium = &release.media[0];
    assert_eq!(
        (
            medium.position,
            medium.format.as_deref(),
            medium.title.as_deref()
        ),
        (1, Some("CD"), None)
    );
    let titles: Vec<&str> = medium.tracks.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(
        titles,
        [
            "Harbour Lights",
            "Paper Satellites",
            "Salt in the Wiring",
            "Night Ferry",
            "Coastline (Interlude)",
            "Low Tide Radio"
        ]
    );
    let first = release.track(0, 0).expect("track");
    assert_eq!(first.id, "b1c3e5a7-0001-4d2f-8e6a-1c3e5a7b9d01");
    assert_eq!(first.recording_id, "d2e4f6a8-0001-4b3c-9d5e-2f4a6c8e0b01");
    assert_eq!((first.position, first.number.as_str()), (1, "1"));
    assert_eq!(first.length_ms, Some(296_000));
    assert_eq!(first.artist, "Northern Static");
    assert_eq!(first.artist_ids, strings(&[NORTHERN_STATIC]));
    assert_eq!(first.isrcs, strings(&["GBXYZ0900001"]));
    assert!(release.track(0, 4).expect("track").isrcs.is_empty());
    assert_eq!(release.track(0, 6), None);
    assert_eq!(release.track(1, 0), None);
}

#[test]
fn multi_disc_release_with_missing_lengths() {
    let release = deluxe();
    assert_eq!(release.title, "Low Tide Radio (Deluxe Edition)");
    let positions: Vec<u32> = release.media.iter().map(|m| m.position).collect();
    assert_eq!(positions, [1, 2], "media in position order");
    assert_eq!(release.media[1].title.as_deref(), Some("Bonus Disc"));
    assert_eq!(release.track_count(), 9);
    // No genre on the release or its group: the artist's.
    assert_eq!(release.genres, strings(&["shoegaze"]));
    let bonus = &release.media[1].tracks;
    assert_eq!(bonus[0].length_ms, Some(301_000), "the recording's length");
    assert_eq!(bonus[1].length_ms, None, "no length anywhere");
    assert_eq!(
        bonus[1].title, "Night Ferry (Live at the Pier)",
        "the track's title"
    );
    assert_eq!(bonus[2].length_ms, Some(188_000));
    let labels: Vec<(Option<&str>, Option<&str>)> = release
        .labels
        .iter()
        .map(|l| (l.name.as_deref(), l.catalog_number.as_deref()))
        .collect();
    assert_eq!(
        labels,
        [
            (Some("Harbour Records"), Some("HR-012D")),
            (Some("Tidewater Music"), Some("TWM 2019-07"))
        ]
    );
}

#[test]
fn various_artists_credits() {
    let release = various();
    assert_eq!(release.artist, "Various Artists");
    assert_eq!(release.artist_ids, strings(&[VARIOUS_ARTISTS]));
    assert!(release.is_various_artists());
    assert_eq!(release.secondary_types, strings(&["Compilation"]));
    assert!(release.genres.is_empty());
    assert_eq!(release.barcode, None, "empty barcode");
    assert_eq!(release.labels.len(), 1);
    assert_eq!(
        (
            release.labels[0].name.as_deref(),
            release.labels[0].catalog_number.as_deref()
        ),
        (None, None),
        "placeholders"
    );
    let tracks = &release.media[0].tracks;
    let credits: Vec<&str> = tracks.iter().map(|t| t.artist.as_str()).collect();
    assert_eq!(
        credits,
        [
            "Ilse Corva",
            "Halvard Trio feat. Mara V.",
            "Northern Static",
            "Various Artists"
        ],
        "credited names with join phrases; recording credit, then release credit"
    );
    assert_eq!(tracks[1].artist_ids, strings(&[HALVARD_TRIO, MARA_VELDEN]));
    assert_eq!(tracks[2].artist_ids, strings(&[NORTHERN_STATIC]));
    assert_eq!(tracks[3].artist_ids, strings(&[VARIOUS_ARTISTS]));
    assert_eq!(
        tracks[1].length_ms,
        Some(276_500),
        "the track's length wins"
    );
    assert_eq!(tracks[3].length_ms, None);
    assert!(tracks[2].isrcs.is_empty(), "no isrcs key");
}

#[test]
fn lenient_parsing() {
    // Numbers as strings, text as numbers, nulls everywhere, no positions.
    let json = r#"{
      "id": " 5F6C2A3E-8B1D-4C9A-9E2F-1A7B3C5D7E90 ", "title": 1979, "artist-credit": null,
      "label-info": null, "release-group": null, "genres": null,
      "media": [{"position": null, "format": null, "tracks": [
        {"id": "t2", "title": "Second", "length": "180000", "recording": null},
        {"id": "t1", "position": "1", "number": "", "title": "", "length": -5,
         "recording": {"id": "r1", "title": "From the recording", "length": 1000.0}}
      ]}]
    }"#;
    let release = mb::parse_release(json).expect("parse");
    assert_eq!(release.title, "1979");
    assert_eq!(release.artist, "");
    assert!(release.labels.is_empty() && release.genres.is_empty());
    let medium = &release.media[0];
    assert_eq!((medium.position, medium.format.as_deref()), (1, None));
    let t: Vec<(&str, u32, &str, &str, Option<u64>)> = medium
        .tracks
        .iter()
        .map(|t| {
            (
                t.id.as_str(),
                t.position,
                t.number.as_str(),
                t.title.as_str(),
                t.length_ms,
            )
        })
        .collect();
    assert_eq!(
        t,
        [
            ("t2", 1, "1", "Second", Some(180_000)),
            ("t1", 1, "1", "From the recording", Some(1_000)),
        ]
    );
    assert!(matches!(mb::parse_release("{}"), Err(MbError::Parse(_))));
    assert!(matches!(
        mb::parse_release("[1, 2]"),
        Err(MbError::Parse(_))
    ));
    assert!(matches!(mb::parse_search("<html>"), Err(MbError::Parse(_))));
    assert_eq!(mb::parse_search(r#"{"error": "x"}"#), Ok(vec![]));
}

// -- Errors and pacing ---------------------------------------------------------------

#[test]
fn http_errors_map_to_mb_errors() {
    const NOT_FOUND: &str = r#"{"error": "Not Found", "help": "For usage, please see: https://musicbrainz.org/development/mmd"}"#;
    const INVALID: &str = r#"{"error": "Invalid inc parameter.", "help": "For usage, please see: https://musicbrainz.org/development/mmd"}"#;
    const BUSY: &str =
        "<html><head><title>503 Service Temporarily Unavailable</title></head></html>";
    let cases: [(u16, Headers, &str, MbError); 8] = [
        (
            503,
            &[("Retry-After", "1")],
            BUSY,
            MbError::Backoff { retry_after_s: 2 },
        ),
        (
            503,
            &[("Retry-After", "7")],
            "",
            MbError::Backoff { retry_after_s: 7 },
        ),
        (503, &[], BUSY, MbError::Backoff { retry_after_s: 2 }),
        (
            429,
            &[("Retry-After", "30")],
            "",
            MbError::Backoff { retry_after_s: 30 },
        ),
        (429, &[], "", MbError::Backoff { retry_after_s: 60 }),
        (404, &[], NOT_FOUND, MbError::NotFound),
        (400, &[], INVALID, MbError::Status(400)),
        (502, &[], BUSY, MbError::Status(502)),
    ];
    for (status, headers, body, want) in cases {
        let mock = MockHttp::new();
        mock.on_with_headers(&lookup_prefix(SINGLE_ID), status, headers, body.as_bytes());
        let got = mb::fetch_release(&mock, SINGLE_ID);
        assert_eq!(got, Err(want.clone()), "{status} {headers:?}");
        assert_eq!(
            want.is_retryable(),
            !matches!(want, MbError::NotFound | MbError::Status(400)),
            "{want:?}"
        );
    }
    assert_eq!(
        MbError::Backoff { retry_after_s: 2 }.retry_after_s(),
        Some(2)
    );

    // Search errors map the same way.
    let mock = MockHttp::new();
    mock.on_with_headers(SEARCH_PREFIX, 503, &[("Retry-After", "4")], BUSY.as_bytes());
    assert_eq!(
        mb::search_releases(&mock, "Northern Static", "Low Tide Radio", None),
        Err(MbError::Backoff { retry_after_s: 4 })
    );

    // A maintenance page with status 200 is not JSON.
    let mock = MockHttp::new();
    mock.on(
        &lookup_prefix(SINGLE_ID),
        200,
        "<html><body>Down for maintenance</body></html>",
    );
    let err = mb::fetch_release(&mock, SINGLE_ID).expect_err("malformed");
    assert!(matches!(err, MbError::Parse(_)), "{err:?}");
    assert!(!err.is_retryable());

    // Transport failures.
    let mock = MockHttp::new();
    mock.on_error(&lookup_prefix(SINGLE_ID), NetError::Timeout);
    let err = mb::fetch_release(&mock, SINGLE_ID).expect_err("timeout");
    assert_eq!(err, MbError::Net(NetError::Timeout));
    assert!(err.is_retryable());

    // Not an MBID: nothing is sent.
    let mock = MockHttp::new();
    for bad in [
        "",
        "low tide radio",
        "https://musicbrainz.org/artist/e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b",
    ] {
        assert_eq!(
            mb::fetch_release(&mock, bad),
            Err(MbError::InvalidId(bad.trim().to_string()))
        );
    }
    assert_eq!(mock.request_count(), 0);
}

#[test]
fn requests_are_paced_through_the_shared_limiter() {
    let clock = Arc::new(ManualClock::new());
    let limiter = RateLimiter::with_clock(Duration::ZERO, clock.clone());
    let mock = MockHttp::new();
    mock.on(SEARCH_PREFIX, 200, SEARCH);
    mock.on(&lookup_prefix(SINGLE_ID), 200, RELEASE_SINGLE);
    let http = mb::limited(&mock, &limiter);
    mb::search_releases(&http, "Northern Static", "Low Tide Radio", Some(6)).expect("search");
    mb::fetch_release(&http, SINGLE_ID).expect("lookup");
    mb::fetch_release(&http, SINGLE_ID).expect("lookup again");
    assert_eq!(clock.sleeps(), [SEC, SEC], "one request per second");

    // A 429 with Retry-After defers the host; the next request is answered by the
    // limiter without being sent.
    let busy = MockHttp::new();
    busy.on_with_headers(
        &lookup_prefix(SINGLE_ID),
        429,
        &[("Retry-After", "30")],
        b"",
    );
    let http = mb::limited(&busy, &limiter);
    clock.advance(SEC);
    let backoff = Err(MbError::Backoff { retry_after_s: 30 });
    assert_eq!(mb::fetch_release(&http, SINGLE_ID), backoff);
    assert_eq!(mb::fetch_release(&http, SINGLE_ID), backoff);
    assert_eq!(busy.request_count(), 1);
    assert_eq!(clock.sleeps(), [SEC, SEC]);
    assert_eq!(limiter.wait_time(mb::MB_HOST), Duration::from_secs(30));
}

// -- Matching ------------------------------------------------------------------------

#[test]
fn numbers_decide_when_everything_agrees() {
    let release = single();
    let order = [3usize, 1, 6, 2, 5, 4];
    let files: Vec<LocalTrack> = order
        .iter()
        .map(|&n| {
            let t = release.track(0, n - 1).expect("track");
            let ms = t.length_ms.expect("length") + 900;
            local(&t.title, ms, Some(1), Some(n as u32))
        })
        .collect();
    let m = mb::match_tracks(&files, &release);
    assert!(m.by_number);
    let want: Vec<Option<(usize, usize)>> = order.iter().map(|&n| Some((0, n - 1))).collect();
    assert_eq!(m.assignments, want);
    assert!(m.score > 0.99, "{}", m.score);
    assert!(!m.titles_ignored);
    assert!(m.pair_scores.iter().all(|&s| s > 0.99));
    assert!(m.unmatched_local.is_empty() && m.unmatched_release.is_empty());
    assert_eq!(m.medium, None);
}

#[test]
fn shuffled_files_without_numbers_align_by_title_and_length() {
    let release = single();
    let files = [
        local("Night Ferry", 207_000, None, None),
        local("01 - harbour lights", 295_200, None, None),
        local("Low Tide Radio", 366_000, None, None),
        local("Salt in the Wiring (2009 Remaster)", 319_900, None, None),
        local("Coastline", 71_000, None, None),
        local("PAPER SATELLITES", 242_000, None, None),
    ];
    let m = mb::match_tracks(&files, &release);
    assert!(!m.by_number);
    let want: Vec<Option<(usize, usize)>> =
        [3, 0, 5, 2, 4, 1].iter().map(|&t| Some((0, t))).collect();
    assert_eq!(m.assignments, want);
    // Two titles only match without their decorations (0.9 → pair score 0.9).
    assert!((m.score - 5.8 / 6.0).abs() < 1e-4, "{}", m.score);
}

#[test]
fn missing_and_bonus_tracks_stay_unmatched() {
    let release = single();
    let files = [
        local("Harbour Lights", 296_000, Some(1), Some(1)),
        local("Paper Satellites", 241_133, Some(1), Some(2)),
        local("Night Ferry", 205_960, Some(1), Some(4)),
        local("Low Tide Radio", 367_213, Some(1), Some(6)),
        local("Sleepwalker's Coda", 412_000, Some(1), Some(7)),
    ];
    let m = mb::match_tracks(&files, &release);
    assert!(!m.by_number);
    assert_eq!(
        m.assignments,
        [Some((0, 0)), Some((0, 1)), Some((0, 3)), Some((0, 5)), None]
    );
    assert_eq!(m.unmatched_local, [4]);
    assert_eq!(m.unmatched_release, [(0, 2), (0, 4)]);
    assert_eq!(m.pair_scores[4], 0.0);
    // Four perfect pairs over six release tracks.
    assert!((m.score - 4.0 / 6.0).abs() < 1e-4, "{}", m.score);
}

#[test]
fn generic_titles_match_by_length() {
    let release = single();
    let order = [5usize, 2, 0, 4, 1, 3];
    let files: Vec<LocalTrack> = order
        .iter()
        .enumerate()
        .map(|(k, &i)| {
            let ms = release
                .track(0, i)
                .and_then(|t| t.length_ms)
                .expect("length");
            local(&format!("Track {:02}", k + 1), ms + 1_200, None, None)
        })
        .collect();
    let m = mb::match_tracks(&files, &release);
    let want: Vec<Option<(usize, usize)>> = order.iter().map(|&i| Some((0, i))).collect();
    assert_eq!(m.assignments, want);
    // Unknown titles count half: 0.5·0.5 + 0.5·1.
    assert!((m.score - 0.75).abs() < 1e-4, "{}", m.score);
}

#[test]
fn wrong_track_numbers_fall_back_to_alignment() {
    let release = single();
    // The first two files carry each other's numbers (another edition's order).
    let files = [
        local("Harbour Lights", 296_000, None, Some(2)),
        local("Paper Satellites", 241_133, None, Some(1)),
        local("Salt in the Wiring", 318_400, None, Some(3)),
        local("Night Ferry", 205_960, None, Some(4)),
        local("Coastline (Interlude)", 72_000, None, Some(5)),
        local("Low Tide Radio", 367_213, None, Some(6)),
    ];
    let m = mb::match_tracks(&files, &release);
    assert!(!m.by_number);
    let want: Vec<Option<(usize, usize)>> = (0..6).map(|t| Some((0, t))).collect();
    assert_eq!(m.assignments, want);
    // A disagreeing number costs 10 %.
    assert!((m.pair_scores[0] - 0.9).abs() < 1e-4);
    assert!((m.score - 5.8 / 6.0).abs() < 1e-4, "{}", m.score);
}

#[test]
fn titles_in_another_script_are_ignored() {
    let release = single();
    let names = [
        "Огни гавани",
        "Бумажные спутники",
        "Соль в проводах",
        "Ночной паром",
        "Побережье",
        "Радио отлива",
    ];
    let files: Vec<LocalTrack> = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let ms = release
                .track(0, i)
                .and_then(|t| t.length_ms)
                .expect("length");
            local(name, ms, None, Some(i as u32 + 1))
        })
        .collect();
    let m = mb::match_tracks(&files, &release);
    assert!(m.by_number, "the titles would have vetoed every pair");
    assert!(m.titles_ignored);
    let want: Vec<Option<(usize, usize)>> = (0..6).map(|t| Some((0, t))).collect();
    assert_eq!(m.assignments, want);
    assert!((m.score - 0.75).abs() < 1e-4, "{}", m.score);
}

#[test]
fn bonus_disc_tagged_as_disc_one_finds_its_medium() {
    let release = deluxe();
    let files = [
        local("Harbour Lights (Demo)", 301_000, Some(1), Some(1)),
        local("Night Ferry (Live at the Pier)", 254_000, Some(1), Some(2)),
        local("Lantern Song", 188_500, Some(1), Some(3)),
    ];
    let m = mb::match_tracks(&files, &release);
    assert_eq!(m.medium, Some(1));
    assert!(m.by_number);
    assert_eq!(m.assignments, [Some((1, 0)), Some((1, 1)), Some((1, 2))]);
    assert!(m.unmatched_release.is_empty());
    // The live track has no length on MusicBrainz: 0.5·1 + 0.5·0.5.
    assert!((m.pair_scores[1] - 0.75).abs() < 1e-4);
    assert!((m.score - 2.75 / 3.0).abs() < 1e-4, "{}", m.score);
    assert_eq!(mb::choose_medium(&files, &release), Some(1));

    // Disc one alone fits poorly; a medium that does not exist matches nothing.
    let first = mb::match_medium(&files, &release, 0);
    assert!(first.score < 0.5, "{}", first.score);
    let none = mb::match_medium(&files, &release, 7);
    assert_eq!(none.assignments, [None, None, None]);
    assert_eq!((none.score, none.medium), (0.0, Some(7)));

    let tags = mb::proposed_tags(&release, 1, 1, 0);
    let get = |name: &str| {
        tags.iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(get("Title"), Some("Night Ferry (Live at the Pier)"));
    assert_eq!(get("Track number"), Some("2"));
    assert_eq!(get("Total tracks"), Some("3"));
    assert_eq!(get("Disc number"), Some("2"));
    assert_eq!(get("Total discs"), Some("2"));
    assert_eq!(get("Genre"), Some("Shoegaze"));
    assert_eq!(get("LABEL"), Some("Harbour Records; Tidewater Music"));
    assert_eq!(get("CATALOGNUMBER"), Some("HR-012D; TWM 2019-07"));
    assert_eq!(get("ISRC"), None);
    assert_eq!(get("MEDIA"), Some("CD"));
    let override_total = mb::proposed_tags(&release, 1, 1, 3);
    assert!(override_total.contains(&("Total discs".to_string(), "3".to_string())));
}

#[test]
fn one_disc_of_a_set_with_disc_numbers() {
    let release = deluxe();
    let disc_one: Vec<LocalTrack> = release.media[0]
        .tracks
        .iter()
        .map(|t| {
            local(
                &t.title,
                t.length_ms.unwrap_or(0),
                Some(1),
                Some(t.position),
            )
        })
        .collect();
    let m = mb::match_tracks(&disc_one, &release);
    assert_eq!(m.medium, Some(0));
    assert!(m.by_number);
    assert!((m.score - 1.0).abs() < 1e-4, "{}", m.score);
    assert_eq!(mb::choose_medium(&disc_one, &release), Some(0));

    // All nine files with disc numbers: the whole release, by numbers.
    let mut all: Vec<LocalTrack> = Vec::new();
    for medium in release.media.iter().rev() {
        for t in medium.tracks.iter().rev() {
            let ms = t.length_ms.unwrap_or(254_000);
            all.push(local(&t.title, ms, Some(medium.position), Some(t.position)));
        }
    }
    let m = mb::match_tracks(&all, &release);
    assert_eq!(m.medium, None);
    assert!(m.by_number);
    let want: Vec<Option<(usize, usize)>> = [
        (1, 2),
        (1, 1),
        (1, 0),
        (0, 5),
        (0, 4),
        (0, 3),
        (0, 2),
        (0, 1),
        (0, 0),
    ]
    .into_iter()
    .map(Some)
    .collect();
    assert_eq!(m.assignments, want);
    assert!(m.unmatched_local.is_empty() && m.unmatched_release.is_empty());
}

#[test]
fn empty_inputs_match_nothing() {
    let release = single();
    let m = mb::match_tracks(&[], &release);
    assert!(m.assignments.is_empty());
    assert_eq!(m.score, 0.0);
    assert_eq!(m.unmatched_release.len(), 6);
    assert_eq!(mb::choose_medium(&[], &release), None);

    let files = [local("Harbour Lights", 296_000, None, Some(1))];
    let m = mb::match_tracks(&files, &Release::default());
    assert_eq!(m.assignments, [None]);
    assert_eq!(m.unmatched_local, [0]);
    assert_eq!(m.score, 0.0);
    assert_eq!(mb::choose_medium(&files, &Release::default()), None);
}

#[test]
fn local_tracks_from_library_tracks() {
    let track = TrackInfo {
        title: "Night Ferry".into(),
        duration_ms: 205_960,
        track_no: 4,
        disc_no: 0,
        ..TrackInfo::default()
    };
    assert_eq!(
        LocalTrack::from_track(&track),
        local("Night Ferry", 205_960, None, Some(4))
    );
}

// -- Proposed tags -------------------------------------------------------------------

#[test]
fn proposed_tags_of_a_single_disc_track() {
    let tags = mb::proposed_tags(&single(), 0, 0, 0);
    assert_eq!(
        tags,
        pairs(&[
            ("Title", "Harbour Lights"),
            ("Artist", "Northern Static"),
            ("Album", "Low Tide Radio"),
            ("Album artist", "Northern Static"),
            ("Date", "2009-03-16"),
            ("Track number", "1"),
            ("Total tracks", "6"),
            ("Disc number", "1"),
            ("Total discs", "1"),
            ("Genre", "Dream Pop"),
            ("MUSICBRAINZ_ALBUMID", SINGLE_ID),
            (
                "MUSICBRAINZ_RELEASETRACKID",
                "b1c3e5a7-0001-4d2f-8e6a-1c3e5a7b9d01"
            ),
            (
                "MUSICBRAINZ_TRACKID",
                "d2e4f6a8-0001-4b3c-9d5e-2f4a6c8e0b01"
            ),
            ("MUSICBRAINZ_ARTISTID", NORTHERN_STATIC),
            ("MUSICBRAINZ_ALBUMARTISTID", NORTHERN_STATIC),
            ("MUSICBRAINZ_RELEASEGROUPID", GROUP_ID),
            ("LABEL", "Harbour Records"),
            ("CATALOGNUMBER", "HR-012"),
            ("BARCODE", "5051234567890"),
            ("RELEASECOUNTRY", "GB"),
            ("RELEASETYPE", "album"),
            ("RELEASESTATUS", "official"),
            ("ORIGINALDATE", "2009-03-16"),
            ("MEDIA", "CD"),
            ("ISRC", "GBXYZ0900001"),
        ])
    );
    assert!(mb::proposed_tags(&single(), 0, 6, 0).is_empty());
    assert!(mb::proposed_tags(&single(), 1, 0, 0).is_empty());
}

#[test]
fn proposed_tags_of_a_compilation_track() {
    let tags = mb::proposed_tags(&various(), 0, 1, 0);
    let artist_ids = format!("{HALVARD_TRIO}; {MARA_VELDEN}");
    assert_eq!(
        tags,
        pairs(&[
            ("Title", "Undertow"),
            ("Artist", "Halvard Trio feat. Mara V."),
            ("Album", "Harbour Nights"),
            ("Album artist", "Various Artists"),
            ("Date", "2021-11-05"),
            ("Track number", "2"),
            ("Total tracks", "4"),
            ("Disc number", "1"),
            ("Total discs", "1"),
            ("MUSICBRAINZ_ALBUMID", VA_RELEASE_ID),
            (
                "MUSICBRAINZ_RELEASETRACKID",
                "c4d6e8f0-0002-4a1b-8c2d-3e4f5a6b7c02"
            ),
            (
                "MUSICBRAINZ_TRACKID",
                "e5f7a9b1-0002-4c2d-9e3f-4a5b6c7d8e02"
            ),
            ("MUSICBRAINZ_ARTISTID", artist_ids.as_str()),
            ("MUSICBRAINZ_ALBUMARTISTID", VARIOUS_ARTISTS),
            ("MUSICBRAINZ_RELEASEGROUPID", VA_GROUP_ID),
            ("RELEASECOUNTRY", "XW"),
            ("RELEASETYPE", "album; compilation"),
            ("RELEASESTATUS", "official"),
            ("ORIGINALDATE", "2021-11-05"),
            ("MEDIA", "Digital Media"),
            ("ISRC", "NOX812100202; NOX812100299"),
        ])
    );
}

#[test]
fn proposed_field_names_are_canonical() {
    for release in [single(), deluxe(), various()] {
        for (m, medium) in release.media.iter().enumerate() {
            for t in 0..medium.tracks.len() {
                for (name, value) in mb::proposed_tags(&release, m, t, 0) {
                    assert_eq!(fields::canonical_name(&name), Some(name.clone()));
                    assert!(
                        !value.is_empty() && value.trim() == value,
                        "{name}: {value:?}"
                    );
                }
            }
        }
    }
}

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("lorem-mb-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        Temp(dir)
    }

    fn path(&self, file: &str) -> PathBuf {
        self.0.join(file)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn edits(tags: &[(String, String)]) -> Vec<Edit> {
    tags.iter()
        .map(|(name, value)| Edit::Set {
            name: name.clone(),
            values: fields::split(name, value),
        })
        .collect()
}

/// Every proposed field round-trips through `tags::write` and `read_fields` in Vorbis
/// comments, ID3v2.4, MP4 and APEv2 — standard fields and MusicBrainz custom fields
/// alike.
#[test]
fn proposed_tags_survive_the_tag_writer() {
    let tmp = Temp::new("roundtrip");
    let (single, various) = (single(), various());
    let cases: [(&str, &Release, usize); 8] = [
        ("single.flac", &single, 0),
        ("single.mp3", &single, 0),
        ("single.m4a", &single, 0),
        ("single.wv", &single, 0),
        ("various.flac", &various, 1),
        ("various.mp3", &various, 1),
        ("various.m4a", &various, 1),
        ("various.wv", &various, 1),
    ];
    for (file, release, track) in cases {
        let path = tmp.path(file);
        match file.rsplit('.').next() {
            Some("flac") => {
                let samples = sweep(44_100, 2, 4_410, 0.5);
                fixtures::write_flac(&path, 44_100, 2, Pcm::I16, &samples)
            }
            Some("mp3") => fixtures::write_mp3_silent(&path, 2, 10),
            Some("wv") => {
                let fixture = fixtures::WavPackFixture {
                    rate: 44_100,
                    channels: 2,
                    pcm: Pcm::I16,
                    hybrid_bits: None,
                    correction: false,
                };
                fixtures::write_wavpack(&path, &sweep(44_100, 2, 4_410, 0.5), &fixture)
            }
            _ => fixtures::write_m4a_stub(&path, 44_100, 2, 43),
        }
        .expect("fixture");
        let tags = mb::proposed_tags(release, 0, track, 0);
        write::write(&path, &edits(&tags)).expect("write");
        let read = fields::read_fields(&path).expect("read");
        for (name, value) in &tags {
            let got = read
                .fields
                .iter()
                .find(|f| &f.name == name)
                .map(|f| f.values.clone())
                .unwrap_or_default();
            assert_eq!(got, fields::split(name, value), "{file}: {name}");
        }
    }

    // ID3v2: the MusicBrainz IDs in Picard's TXXX frames, except the recording ID,
    // which lofty has no ID3v2 key for (Picard writes UFID:http://musicbrainz.org);
    // label, ISRC, media and original date in their own frames.
    let mut file = File::open(tmp.path("various.mp3")).expect("open");
    let mp3 = MpegFile::read_from(&mut file, ParseOptions::new()).expect("mpeg");
    let id3 = mp3.id3v2().expect("id3v2");
    let txxx: Vec<&str> = id3
        .into_iter()
        .filter_map(|f| match f {
            Frame::UserText(u) => Some(u.description.as_str()),
            _ => None,
        })
        .collect();
    for desc in [
        "MusicBrainz Album Id",
        "MusicBrainz Release Track Id",
        "MusicBrainz Artist Id",
        "MusicBrainz Album Artist Id",
        "MusicBrainz Release Group Id",
        "MUSICBRAINZ_TRACKID",
        "RELEASECOUNTRY",
        "RELEASETYPE",
        "RELEASESTATUS",
    ] {
        assert!(txxx.contains(&desc), "{desc}: {txxx:?}");
    }
    let ids: Vec<&str> = id3.into_iter().map(|f| f.id_str()).collect();
    for id in ["TSRC", "TMED", "TDOR"] {
        assert!(ids.contains(&id), "{id}: {ids:?}");
    }
    let mut file = File::open(tmp.path("single.mp3")).expect("open");
    let mp3 = MpegFile::read_from(&mut file, ParseOptions::new()).expect("mpeg");
    let id3 = mp3.id3v2().expect("id3v2");
    assert!(id3.into_iter().any(|f| f.id_str() == "TPUB"), "label");
    assert!(id3.into_iter().any(
        |f| matches!(f, Frame::UserText(u) if u.description == "CATALOGNUMBER" || u.description == "BARCODE")
    ));

    // MP4: Picard's freeform names.
    let mut file = File::open(tmp.path("various.m4a")).expect("open");
    let mp4 = Mp4File::read_from(&mut file, ParseOptions::new()).expect("mp4");
    let ilst = mp4.ilst().expect("ilst");
    let freeform = |name: &'static str| AtomIdent::Freeform {
        mean: Cow::Borrowed("com.apple.iTunes"),
        name: Cow::Borrowed(name),
    };
    for name in [
        "MusicBrainz Album Id",
        "MusicBrainz Release Track Id",
        "MusicBrainz Track Id",
        "MusicBrainz Artist Id",
        "MusicBrainz Album Artist Id",
        "MusicBrainz Release Group Id",
        "ISRC",
        "MEDIA",
    ] {
        assert!(ilst.get(&freeform(name)).is_some(), "{name}");
    }
}

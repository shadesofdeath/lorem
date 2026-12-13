//! Phase 11: CUE sheets end to end (README §9 "CUE sheet", FLAC "Gömülü CUESHEET").
//! External sheets and embedded FLAC cue sheets become virtual tracks `path#N` in the
//! loader, folder expansion, the library scanner and watcher updates, playlists
//! (M3U8 / PLS, saved playlists) and the resume point, and their regions join
//! gaplessly in the engine. Everything runs in temporary folders, with the capture
//! output (no audio device, no sound) and without the network.

use lorem::app::controller::{Controller, Persist};
use lorem::app::loader::{load_now, refresh_now, AddMode};
use lorem::app::model::Model;
use lorem::app::player;
use lorem::audio::engine::{Backend, Engine, Event, Source};
use lorem::audio::fixtures::{
    flac_add_metadata, flac_cuesheet, quantize, sweep, write_flac, write_wav, Pcm,
};
use lorem::audio::output::{OutFormat, OutputKind};
use lorem::config::state::{ResumeState, ResumeStatus};
use lorem::config::Paths;
use lorem::library::db::Db;
use lorem::library::query::compile;
use lorem::library::scan::{scan, update_paths, ScanResult};
use lorem::library::track::TrackInfo;
use lorem::playlist::format::{write_m3u8, write_pls};
use lorem::playlist::persist::entry_for;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::tags::cue::{expand_cue, read_tracks};
use lorem::ui::state::UiState;
use lorem::ui::theme::{SystemTheme, ThemeMode};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const RATE: u32 = 44_100;
const NOW: i64 = 1_800_000_000;

/// A temporary folder, removed on drop.
struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Temp {
        let d = std::env::temp_dir().join(format!("lorem-cue-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("temp dir");
        Temp(d)
    }

    /// A path below the folder; its parent folders are created.
    fn at(&self, rel: &str) -> PathBuf {
        let p = self.0.join(rel);
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).expect("dir");
        }
        p
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(p: &Path) -> String {
    p.to_str().expect("utf-8 path").to_owned()
}

/// Three tracks of `image` at 0, 2 and 4.493 s (`00:04:37`).
fn sheet(image: &str) -> String {
    format!(
        "REM GENRE Ambient\r\nREM DATE 2026\r\nREM COMMENT \"made for tests\"\r\n\
         PERFORMER \"Lorem Band\"\r\nTITLE \"Regions\"\r\nFILE \"{image}\" WAVE\r\n\
         \x20 TRACK 01 AUDIO\r\n    TITLE \"One\"\r\n    INDEX 01 00:00:00\r\n\
         \x20 TRACK 02 AUDIO\r\n    TITLE \"Two\"\r\n    PERFORMER \"Guest\"\r\n\
         \x20   INDEX 00 00:01:50\r\n    INDEX 01 00:02:00\r\n\
         \x20 TRACK 03 AUDIO\r\n    TITLE \"Three\"\r\n    INDEX 01 00:04:37\r\n"
    )
}

/// A 16-bit sweep of `seconds` (samples as written).
fn signal(rate: u32, channels: u16, seconds: f64) -> Vec<f32> {
    sweep(rate, channels, (f64::from(rate) * seconds) as usize, 0.8)
        .into_iter()
        .map(|s| quantize(s, Pcm::I16))
        .collect()
}

/// An album folder: a 6 s `image.wav` (44.1 kHz stereo) and `album.cue`.
fn album(dir: &Path) -> Vec<f32> {
    std::fs::create_dir_all(dir).expect("dir");
    let s = signal(RATE, 2, 6.0);
    write_wav(&dir.join("image.wav"), RATE, 2, Pcm::I16, &s).expect("image");
    std::fs::write(dir.join("album.cue"), sheet("image.wav")).expect("cue");
    s
}

/// A small silent WAV (8 kHz mono).
fn small_wav(path: &Path, seconds: usize) {
    write_wav(path, 8000, 1, Pcm::I16, &vec![0.0; 8000 * seconds]).expect("wav");
}

/// `path#N` keys of tracks, with the file name only.
fn keys(tracks: &[TrackInfo]) -> Vec<String> {
    tracks
        .iter()
        .map(|t| format!("{}#{}", t.file_name(), t.subsong))
        .collect()
}

fn regions(tracks: &[TrackInfo]) -> Vec<(u32, u64, Option<u64>)> {
    tracks
        .iter()
        .map(|t| (t.subsong, t.start_ms, t.end_ms))
        .collect()
}

const REGIONS: [(u32, u64, Option<u64>); 3] =
    [(1, 0, Some(2000)), (2, 2000, Some(4493)), (3, 4493, None)];

// ---- expansion ------------------------------------------------------------------

#[test]
fn sheets_expand_into_regions_with_metadata() {
    let tmp = Temp::new("expand");
    album(&tmp.0);
    let tracks = expand_cue(&tmp.at("album.cue")).expect("expand");
    let image = text(&tmp.at("image.wav"));
    assert_eq!(regions(&tracks), REGIONS);
    assert_eq!(
        tracks.iter().map(|t| t.duration_ms).collect::<Vec<_>>(),
        [2000, 2493, 1507]
    );
    for (i, t) in tracks.iter().enumerate() {
        assert_eq!(t.path, image);
        assert_eq!(t.key(), format!("{image}#{}", i + 1));
        assert_eq!((t.track_no, t.track_total), (i as u32 + 1, 3));
        assert_eq!(
            (t.album.as_str(), t.album_artist.as_str()),
            ("Regions", "Lorem Band")
        );
        assert_eq!((t.genre.as_str(), t.date.as_str()), ("Ambient", "2026"));
        assert_eq!(t.comment, "made for tests");
        assert_eq!((t.samplerate, t.channels, t.bits), (RATE, 2, 16));
        // The engine plays exactly the region.
        assert_eq!(
            player::source(t),
            Source {
                path: tmp.at("image.wav"),
                start_ms: t.start_ms,
                end_ms: t.end_ms,
                gain: 1.0,
                xfade_ms: 0,
            }
        );
    }
    let titles: Vec<(&str, &str)> = tracks
        .iter()
        .map(|t| (t.title.as_str(), t.artist.as_str()))
        .collect();
    assert_eq!(
        titles,
        [
            ("One", "Lorem Band"),
            ("Two", "Guest"),
            ("Three", "Lorem Band")
        ]
    );
}

#[test]
fn multi_file_sheets_and_missing_images() {
    let tmp = Temp::new("multi");
    write_wav(&tmp.at("cd1.wav"), RATE, 2, Pcm::I16, &signal(RATE, 2, 4.0)).expect("cd1");
    write_wav(&tmp.at("cd2.wav"), RATE, 2, Pcm::I16, &signal(RATE, 2, 3.0)).expect("cd2");
    // The second FILE names `cd2.flac`: the image with the same stem is used.
    let cue = tmp.at("set.cue");
    std::fs::write(
        &cue,
        "TITLE \"Set\"\nFILE \"CD1.WAV\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n\
         TRACK 02 AUDIO\nINDEX 01 00:01:50\nFILE \"cd2.flac\" WAVE\nTRACK 03 AUDIO\n\
         INDEX 01 00:00:00\nTRACK 04 AUDIO\nINDEX 01 00:02:00\n",
    )
    .expect("cue");
    let tracks = expand_cue(&cue).expect("expand");
    assert_eq!(
        keys(&tracks),
        ["CD1.WAV#1", "CD1.WAV#2", "cd2.wav#3", "cd2.wav#4"]
    );
    assert_eq!(
        regions(&tracks),
        [
            (1, 0, Some(1666)),
            (2, 1666, None),
            (3, 0, Some(2000)),
            (4, 2000, None)
        ]
    );
    assert_eq!(
        tracks.iter().map(|t| t.duration_ms).collect::<Vec<_>>(),
        [1666, 2334, 2000, 1000]
    );
    assert!(tracks
        .iter()
        .all(|t| t.track_total == 4 && t.album == "Set"));
    assert_eq!(tracks[0].title, "Track 01");
    // A missing image drops its tracks; with none left the sheet is an error.
    std::fs::remove_file(tmp.at("cd2.wav")).expect("rm");
    assert_eq!(
        keys(&expand_cue(&cue).expect("expand")),
        ["CD1.WAV#1", "CD1.WAV#2"]
    );
    std::fs::remove_file(tmp.at("cd1.wav")).expect("rm");
    assert_eq!(
        expand_cue(&cue),
        Err("image file not found: CD1.WAV".into())
    );
}

#[test]
fn sheets_in_every_encoding() {
    let tmp = Temp::new("encodings");
    small_wav(&tmp.at("a.wav"), 2);
    let body = |title: &str| {
        format!(
            "TITLE \"{title}\"\r\nFILE \"a.wav\" WAVE\r\nTRACK 01 AUDIO\r\nTITLE \"{title}\"\r\n\
             INDEX 01 00:00:00\r\nTRACK 02 AUDIO\r\nINDEX 01 00:01:00\r\n"
        )
    };
    let unicode = body("Çığ Café ♪");
    let mut utf8_bom = b"\xEF\xBB\xBF".to_vec();
    utf8_bom.extend_from_slice(unicode.as_bytes());
    let mut le = vec![0xFF, 0xFE];
    let mut be = vec![0xFE, 0xFF];
    for unit in unicode.encode_utf16() {
        le.extend_from_slice(&unit.to_le_bytes());
        be.extend_from_slice(&unit.to_be_bytes());
    }
    let cue = tmp.at("a.cue");
    for bytes in [unicode.as_bytes().to_vec(), utf8_bom, le, be] {
        std::fs::write(&cue, &bytes).expect("cue");
        let t = expand_cue(&cue).expect("expand");
        assert_eq!(
            (t[0].title.as_str(), t[0].album.as_str()),
            ("Çığ Café ♪", "Çığ Café ♪")
        );
    }
    // Neither UTF-8 nor UTF-16: the system's ANSI code page.
    let legacy = b"Caf\xE9 \xFC\xFD";
    let mut bytes = b"TITLE \"".to_vec();
    bytes.extend_from_slice(legacy);
    bytes
        .extend_from_slice(b"\"\r\nFILE \"a.wav\" WAVE\r\nTRACK 01 AUDIO\r\nINDEX 01 00:00:00\r\n");
    bytes.extend_from_slice(b"TRACK 02 AUDIO\r\nINDEX 01 00:01:00\r\n");
    std::fs::write(&cue, &bytes).expect("cue");
    let want = lorem::sys::text::decode_code_page(legacy, lorem::sys::text::system_code_page());
    let t = expand_cue(&cue).expect("expand");
    assert_eq!(t[0].album, want);
    assert!(t[0].album.starts_with("Caf") && !t[0].album.contains('\u{FFFD}'));
}

#[test]
fn embedded_flac_cuesheets_split_their_file() {
    let tmp = Temp::new("embedded");
    let flac = tmp.at("image.flac");
    write_flac(&flac, RATE, 1, Pcm::I16, &signal(RATE, 1, 3.0)).expect("flac");
    assert_eq!(keys(&read_tracks(&flac).expect("plain")), ["image.flac#0"]);
    let block = flac_cuesheet(&[(1, 0), (2, 44_100), (3, 110_250)], 132_300);
    flac_add_metadata(
        &flac,
        &[
            ("ALBUM", "Tape"),
            ("ARTIST", "Lorem Band"),
            ("CUE_TRACK01_TITLE", "Opening"),
        ],
        &[(5, block)],
    )
    .expect("metadata");
    let tracks = read_tracks(&flac).expect("tracks");
    assert_eq!(
        keys(&tracks),
        ["image.flac#1", "image.flac#2", "image.flac#3"]
    );
    assert_eq!(
        regions(&tracks),
        [(1, 0, Some(1000)), (2, 1000, Some(2500)), (3, 2500, None)]
    );
    let names: Vec<(&str, &str, &str)> = tracks
        .iter()
        .map(|t| (t.title.as_str(), t.artist.as_str(), t.album.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            ("Opening", "Lorem Band", "Tape"),
            ("Track 02", "Lorem Band", "Tape"),
            ("Track 03", "Lorem Band", "Tape")
        ]
    );
    // The loader splits it too; the file still decodes from start to end.
    let l = load_now(std::slice::from_ref(&flac), AddMode::Add);
    assert_eq!(regions(&l.tracks), regions(&tracks));
    let (mut e, sink) = capture();
    e.play(1, player::source(&l.tracks[1]), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    let got = sink.lock().expect("sink").len();
    assert_eq!(got, 66_150 * 2, "1.5 s of mono played as stereo");
}

// ---- loader -----------------------------------------------------------------------

#[test]
fn folders_list_sheet_tracks_instead_of_images() {
    let tmp = Temp::new("loader");
    let lib = tmp.at("lib");
    album(&lib.join("Album"));
    small_wav(&tmp.at(r"lib\Album\extra.wav"), 1);
    // One track per file: a per-track rip whose files stay plain.
    small_wav(&tmp.at(r"lib\Rip\01.wav"), 1);
    small_wav(&tmp.at(r"lib\Rip\02.wav"), 1);
    std::fs::write(
        tmp.at(r"lib\Rip\rip.cue"),
        "FILE \"01.wav\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n\
         FILE \"02.wav\" WAVE\nTRACK 02 AUDIO\nINDEX 01 00:00:00\n",
    )
    .expect("cue");
    // A sheet whose image is missing is left out of a folder silently.
    small_wav(&tmp.at(r"lib\Broken\x.wav"), 1);
    let broken = tmp.at(r"lib\Broken\broken.cue");
    std::fs::write(&broken, sheet("missing.wav")).expect("cue");

    let l = load_now(std::slice::from_ref(&lib), AddMode::Add);
    assert!(l.errors.is_empty(), "{:?}", l.errors);
    assert_eq!(
        keys(&l.tracks),
        [
            "image.wav#1",
            "image.wav#2",
            "image.wav#3",
            "extra.wav#0",
            "x.wav#0",
            "01.wav#0",
            "02.wav#0"
        ]
    );
    assert_eq!(regions(&l.tracks[..3]), REGIONS);
    assert!(l.tracks.iter().all(|t| t.added > 0));

    // The sheet itself, the image alone, and both together.
    let cue = tmp.at(r"lib\Album\album.cue");
    let image = tmp.at(r"lib\Album\image.wav");
    let only_cue = load_now(std::slice::from_ref(&cue), AddMode::Add);
    assert_eq!(regions(&only_cue.tracks), REGIONS);
    let only_image = load_now(std::slice::from_ref(&image), AddMode::Add);
    assert_eq!(keys(&only_image.tracks), ["image.wav#0"]);
    let both = load_now(&[image.clone(), cue.clone()], AddMode::Add);
    assert_eq!(regions(&both.tracks), REGIONS);
    // A sheet added explicitly reports its missing image.
    let bad = load_now(std::slice::from_ref(&broken), AddMode::Add);
    assert!(bad.tracks.is_empty());
    assert_eq!(
        bad.errors,
        vec![(
            text(&broken),
            "image file not found: missing.wav".to_string()
        )]
    );
}

#[test]
fn playlist_files_find_their_virtual_tracks_again() {
    let tmp = Temp::new("lists");
    album(&tmp.0.join("Album"));
    let tracks = expand_cue(&tmp.at(r"Album\album.cue")).expect("expand");
    let entries: Vec<_> = tracks.iter().map(entry_for).collect();
    let mut m3u = write_m3u8(&entries, Some(&tmp.0), true);
    // Foreign lines: a bare `path#N`, a `.cue` location and a missing image.
    m3u.push_str("Album\\image.wav#2\r\nAlbum\\album.cue\r\n");
    m3u.push_str("#EXTINF:9,Gone - Away\r\n#EXTLOREM-REGION:1000,9000\r\nGone\\gone.wav#4\r\n");
    let list = tmp.at("mix.m3u8");
    std::fs::write(&list, &m3u).expect("m3u");
    let l = load_now(std::slice::from_ref(&list), AddMode::NewTab);
    assert!(l.errors.is_empty(), "{:?}", l.errors);
    assert_eq!(
        regions(&l.tracks),
        [
            REGIONS[0],
            REGIONS[1],
            REGIONS[2],
            REGIONS[1],
            REGIONS[0],
            REGIONS[1],
            REGIONS[2],
            (4, 1000, Some(9000))
        ]
    );
    // Found tracks carry the sheet's metadata; the missing one is a stub.
    assert!(l.tracks[..7].iter().all(|t| t.album == "Regions"));
    let gone = &l.tracks[7];
    assert_eq!(
        (gone.artist.as_str(), gone.title.as_str(), gone.duration_ms),
        ("Gone", "Away", 8000)
    );
    // PLS keeps `path#N`; the regions come from the sheet again.
    let pls = tmp.at("mix.pls");
    std::fs::write(&pls, write_pls(&entries)).expect("pls");
    let l = load_now(std::slice::from_ref(&pls), AddMode::NewTab);
    assert_eq!(regions(&l.tracks), REGIONS);
    assert_eq!(l.tracks[1].title, "Two");
}

#[test]
fn refresh_gives_plain_and_virtual_tracks() {
    let tmp = Temp::new("refresh");
    album(&tmp.0);
    small_wav(&tmp.at("plain.wav"), 1);
    let r = refresh_now(&[
        text(&tmp.at("image.wav")),
        text(&tmp.at("plain.wav")),
        text(&tmp.at("gone.wav")),
        "http://radio.example/stream".into(),
    ]);
    assert_eq!(r.mode, AddMode::Refresh);
    assert_eq!(
        keys(&r.tracks),
        [
            "image.wav#0",
            "image.wav#1",
            "image.wav#2",
            "image.wav#3",
            "plain.wav#0"
        ]
    );
    assert_eq!(regions(&r.tracks[1..4]), REGIONS);
}

// ---- library ------------------------------------------------------------------------

fn run_scan(db: &mut Db, roots: &[PathBuf]) -> ScanResult {
    scan(db, roots, NOW, &AtomicBool::new(false), &mut |_| {}).expect("scan")
}

fn update(
    db: &mut Db,
    roots: &[PathBuf],
    changed: &[PathBuf],
    removed: &[PathBuf],
    renamed: &[(PathBuf, PathBuf)],
) -> ScanResult {
    update_paths(db, roots, changed, removed, renamed, NOW).expect("update")
}

/// The library's present tracks as `file#N`, sorted.
fn library(db: &Db) -> Vec<String> {
    let q = compile("", NOW).expect("compile");
    let mut all = keys(
        &db.search(&q, None)
            .expect("search")
            .into_iter()
            .map(|(_, t)| t)
            .collect::<Vec<_>>(),
    );
    all.sort();
    all
}

fn row(db: &Db, path: &Path, subsong: u32) -> Option<(i64, TrackInfo)> {
    db.track_by_path(&text(path), subsong).expect("lookup")
}

/// A small album: an 8 kHz mono 6 s image and its sheet.
fn small_album(dir: &Path) {
    std::fs::create_dir_all(dir).expect("dir");
    small_wav(&dir.join("image.wav"), 6);
    std::fs::write(dir.join("album.cue"), sheet("image.wav")).expect("cue");
}

fn counts(r: &ScanResult) -> (usize, usize, usize, usize) {
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    (r.added, r.updated, r.unchanged, r.missing)
}

#[test]
fn library_scans_store_sheet_tracks_with_stable_keys() {
    let tmp = Temp::new("scan");
    let lib = tmp.at("lib");
    small_album(&lib.join("Album"));
    small_wav(&tmp.at(r"lib\plain.wav"), 1);
    let flac = tmp.at(r"lib\Tape\tape.flac");
    write_flac(&flac, 8000, 1, Pcm::I16, &vec![0.0; 24_000]).expect("flac");
    flac_add_metadata(
        &flac,
        &[],
        &[(5, flac_cuesheet(&[(1, 0), (2, 8000)], 24_000))],
    )
    .expect("metadata");
    let mut db = Db::open_in_memory().expect("db");
    let roots = vec![lib.clone()];
    assert_eq!(counts(&run_scan(&mut db, &roots)), (6, 0, 0, 0));
    assert_eq!(
        library(&db),
        [
            "image.wav#1",
            "image.wav#2",
            "image.wav#3",
            "plain.wav#0",
            "tape.flac#1",
            "tape.flac#2"
        ]
    );
    let image = lib.join(r"Album\image.wav");
    assert!(
        row(&db, &image, 0).is_none(),
        "the image is not a track of its own"
    );
    let (two_id, two) = row(&db, &image, 2).expect("track 2");
    assert_eq!(
        (two.start_ms, two.end_ms, two.title.as_str()),
        (2000, Some(4493), "Two")
    );
    let (_, tape2) = row(&db, &flac, 2).expect("tape 2");
    assert_eq!(
        (tape2.start_ms, tape2.end_ms, tape2.duration_ms),
        (1000, None, 2000)
    );
    db.record_play(&two.key(), NOW).expect("play");

    // Nothing changed: nothing is read (3 files: image, plain, tape).
    assert_eq!(counts(&run_scan(&mut db, &roots)), (0, 0, 3, 0));

    // An edited sheet reads the tracks again; keys and ids stay.
    let cue = lib.join(r"Album\album.cue");
    std::fs::write(
        &cue,
        sheet("image.wav").replace("\"Two\"", "\"Second Title\""),
    )
    .expect("cue");
    assert_eq!(counts(&run_scan(&mut db, &roots)), (0, 3, 2, 0));
    let (id, t) = row(&db, &image, 2).expect("track 2");
    assert_eq!(
        (id, t.title.as_str(), t.play_count),
        (two_id, "Second Title", 1)
    );

    // Without the sheet the image is a plain file; its tracks go missing.
    std::fs::remove_file(&cue).expect("rm");
    assert_eq!(counts(&run_scan(&mut db, &roots)), (1, 0, 2, 3));
    assert!(library(&db).contains(&"image.wav#0".to_string()));
    assert!(!library(&db).contains(&"image.wav#2".to_string()));
    // The sheet comes back: the same rows return, the plain one goes.
    std::fs::write(&cue, sheet("image.wav")).expect("cue");
    assert_eq!(counts(&run_scan(&mut db, &roots)), (0, 3, 2, 1));
    let (id, t) = row(&db, &image, 2).expect("track 2");
    assert_eq!((id, t.play_count, t.start_ms), (two_id, 1, 2000));
    assert_eq!(library(&db).len(), 6);

    // A moved album keeps its ids and statistics.
    std::fs::rename(lib.join("Album"), lib.join("Moved")).expect("move");
    let r = run_scan(&mut db, &roots);
    assert_eq!((r.added, r.updated, r.missing), (0, 1, 0), "{r:?}");
    let (id, t) = row(&db, &lib.join(r"Moved\image.wav"), 2).expect("moved");
    assert_eq!((id, t.play_count, t.end_ms), (two_id, 1, Some(4493)));
    assert_eq!(library(&db).len(), 6);
}

#[test]
fn watcher_batches_follow_sheets() {
    let tmp = Temp::new("watch");
    let lib = tmp.at("lib");
    std::fs::create_dir_all(&lib).expect("lib");
    let mut db = Db::open_in_memory().expect("db");
    let roots = vec![lib.clone()];
    run_scan(&mut db, &roots);
    let none: &[PathBuf] = &[];
    let no_moves: &[(PathBuf, PathBuf)] = &[];
    // A new album folder.
    let dir = lib.join("Album");
    small_album(&dir);
    let r = update(&mut db, &roots, std::slice::from_ref(&dir), none, no_moves);
    assert_eq!(counts(&r), (3, 0, 0, 0));
    let image = dir.join("image.wav");
    let cue = dir.join("album.cue");
    let (one_id, _) = row(&db, &image, 1).expect("track 1");
    // The sheet changes.
    std::fs::write(&cue, sheet("image.wav").replace("\"One\"", "\"First\"")).expect("cue");
    let r = update(&mut db, &roots, std::slice::from_ref(&cue), none, no_moves);
    assert_eq!(counts(&r), (0, 3, 0, 0));
    assert_eq!(
        row(&db, &image, 1).map(|(i, t)| (i, t.title)),
        Some((one_id, "First".into()))
    );
    // The sheet is removed, then comes back.
    std::fs::remove_file(&cue).expect("rm");
    let r = update(&mut db, &roots, none, std::slice::from_ref(&cue), no_moves);
    assert_eq!(counts(&r), (1, 0, 0, 3));
    std::fs::write(&cue, sheet("image.wav")).expect("cue");
    let r = update(&mut db, &roots, std::slice::from_ref(&cue), none, no_moves);
    assert_eq!(counts(&r), (0, 3, 0, 1));
    assert_eq!(row(&db, &image, 1).map(|(i, _)| i), Some(one_id));
    // Renamed away from `.cue`: plain again. Neither file changed, so the rows of
    // each layout come back without a read (a rename keeps the mtime).
    let bak = dir.join("album.cue.bak");
    std::fs::rename(&cue, &bak).expect("rename");
    let r = update(&mut db, &roots, none, none, &[(cue.clone(), bak.clone())]);
    assert_eq!(counts(&r), (0, 0, 1, 3));
    assert_eq!(library(&db), ["image.wav#0"]);
    std::fs::rename(&bak, &cue).expect("rename");
    let r = update(&mut db, &roots, none, none, &[(bak, cue.clone())]);
    assert_eq!(counts(&r), (0, 0, 1, 1));
    assert_eq!(
        row(&db, &image, 1).map(|(i, t)| (i, t.title)),
        Some((one_id, "One".into()))
    );
    // The image itself changes (a longer file): read through its sheet.
    small_wav(&image, 7);
    let r = update(
        &mut db,
        &roots,
        std::slice::from_ref(&image),
        none,
        no_moves,
    );
    assert_eq!(counts(&r), (0, 3, 0, 0));
    let (_, last) = row(&db, &image, 3).expect("track 3");
    assert_eq!(
        (last.start_ms, last.end_ms, last.duration_ms),
        (4493, None, 2507)
    );
    assert_eq!(library(&db), ["image.wav#1", "image.wav#2", "image.wav#3"]);
}

// ---- playlists and the resume point -------------------------------------------------

fn new_controller(gfx: &Gfx) -> Controller {
    let u = UiState::new(ThemeMode::Light, SystemTheme::default());
    let mut c = Controller::new(Model::new(), u);
    c.layout(gfx, 1280, 769);
    c.take_effects();
    c
}

fn items(c: &Controller, pl: usize) -> Vec<TrackInfo> {
    c.m.playlists[pl]
        .items
        .iter()
        .filter_map(|id| c.m.store.get(*id).map(|t| t.as_ref().clone()))
        .collect()
}

#[test]
fn cue_items_survive_a_restart() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let tmp = Temp::new("restart");
    album(&tmp.0.join("music"));
    let paths = Paths::for_dir(&tmp.0.join("profile"));
    paths.ensure();
    let cue = tmp.at(r"music\album.cue");
    let image = text(&tmp.at(r"music\image.wav"));

    // Session 1: the sheet is added and saved.
    let mut c = new_controller(&gfx);
    c.set_persist(Persist::new(paths.clone()));
    assert_eq!(c.restore_playlists(), None);
    c.add_loaded(&gfx, load_now(std::slice::from_ref(&cue), AddMode::Add));
    let pl = c.m.active;
    assert_eq!(regions(&items(&c, pl)), REGIONS);
    c.save_playlists(true);

    // Session 2: stubs keep number and region, so the resume point plays its part.
    let mut c = new_controller(&gfx);
    c.set_persist(Persist::new(paths.clone()));
    assert_eq!(c.restore_playlists(), None);
    let stubs = items(&c, pl);
    assert_eq!(regions(&stubs), REGIONS);
    assert_eq!(
        stubs.iter().map(|t| t.duration_ms).collect::<Vec<_>>(),
        [2000, 2493, 1000],
        "durations from the regions, else from #EXTINF"
    );
    assert_eq!(stubs[1].artist, "Guest");
    let refresh = c.take_effects().refresh;
    assert_eq!(refresh, vec![image.clone()]);
    let resume = ResumeState {
        playlist: pl,
        item: Some(1),
        path: image.clone(),
        subsong: 2,
        position_ms: 700,
        status: ResumeStatus::Paused,
    };
    assert!(c.resume(&resume));
    let n = c.m.now.as_ref().expect("resumed");
    assert_eq!((n.info.subsong, n.position_ms), (2, 700));
    assert_eq!(
        player::source(&n.info),
        Source {
            path: PathBuf::from(&image),
            start_ms: 2000,
            end_ms: Some(4493),
            gain: 1.0,
            xfade_ms: 0,
        }
    );
    // The background refresh brings back the full tags into the same items.
    let ids = c.m.playlists[pl].items.clone();
    c.add_loaded(&gfx, refresh_now(&refresh));
    assert_eq!(c.m.playlists[pl].items, ids);
    let fresh = items(&c, pl);
    assert_eq!(regions(&fresh), REGIONS);
    assert!(fresh
        .iter()
        .all(|t| t.album == "Regions" && t.samplerate == RATE));
    assert_eq!(fresh[2].duration_ms, 1507);
    // The resume point written out names the CUE track.
    let state = c.state_out(&lorem::config::State::default());
    assert_eq!(
        (state.resume.path.as_str(), state.resume.subsong),
        (image.as_str(), 2)
    );
}

// ---- playback ---------------------------------------------------------------------------

fn capture() -> (Engine, Arc<Mutex<Vec<f32>>>) {
    let sink = Arc::new(Mutex::new(Vec::new()));
    let kind = OutputKind::Capture {
        format: OutFormat {
            rate: RATE,
            channels: 2,
            mask: 0x3,
        },
        sink: Arc::clone(&sink),
    };
    let e = Engine::new(kind, Arc::new(|| {})).expect("engine");
    (e, sink)
}

/// Polls until `done` matches an event (or panics after 20 s); returns all events.
fn run_until(e: &mut Engine, done: impl Fn(&Event) -> bool) -> Vec<Event> {
    let start = Instant::now();
    let mut all = Vec::new();
    loop {
        let evs = e.poll();
        let hit = evs.iter().any(&done);
        all.extend(evs);
        if hit {
            return all;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timeout; events: {all:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Plays track `a` then track `b` gaplessly; returns the output and the region
/// lengths the engine reported.
fn play_pair(a: &TrackInfo, b: &TrackInfo) -> (Vec<f32>, Vec<Option<u64>>) {
    let (mut e, sink) = capture();
    e.play(1, player::source(a), 0, false);
    e.set_next(Some((2, player::source(b))));
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    let changed: Vec<u64> = events
        .iter()
        .filter_map(|ev| match ev {
            Event::TrackChanged { token } => Some(*token),
            _ => None,
        })
        .collect();
    // The engine reports the track that is heard; a first region of a few ms
    // (a CD frame boundary just after a whole second) can be over before the
    // output position is next reported, so its TrackChanged may be skipped
    // under load. The second region's must always come.
    let short_first = a
        .end_ms
        .is_some_and(|end| end.saturating_sub(a.start_ms) < 100);
    assert!(
        changed == [1, 2] || (short_first && changed == [2]),
        "{changed:?}: {events:?}"
    );
    let durations = events
        .iter()
        .filter_map(|ev| match ev {
            Event::Opened { duration_ms, .. } => Some(*duration_ms),
            _ => None,
        })
        .collect();
    let out = sink.lock().expect("sink").clone();
    (out, durations)
}

#[test]
fn regions_join_gaplessly_and_bit_exact() {
    let tmp = Temp::new("gapless");
    let signal = album(&tmp.0);
    let tracks = expand_cue(&tmp.at("album.cue")).expect("expand");
    // Region boundaries in frames, as the engine computes them (ms × rate / 1000).
    let frame = |ms: u64| (ms * u64::from(RATE) / 1000) as usize;
    let (b1, b2) = (frame(2000), frame(4493));
    let end = signal.len() / 2;

    let (out, durations) = play_pair(&tracks[0], &tracks[1]);
    assert_eq!(durations, [Some(2000), Some(2493)]);
    assert_eq!(out.len(), b2 * 2, "no frame lost or added");
    let first_diff = out.iter().zip(&signal[..b2 * 2]).position(|(g, s)| g != s);
    assert_eq!(first_diff, None, "tracks 1 → 2 differ from the image");

    let (out, durations) = play_pair(&tracks[1], &tracks[2]);
    assert_eq!(durations, [Some(2493), Some(6000 - 4493)]);
    assert_eq!(out.len(), (end - b1) * 2, "no frame lost or added");
    let first_diff = out.iter().zip(&signal[b1 * 2..]).position(|(g, s)| g != s);
    assert_eq!(first_diff, None, "tracks 2 → 3 differ from the image");
}

#[test]
fn cd_frame_boundaries_join_without_a_gap() {
    // Sheets count in CD frames (1/75 s), read as whole ms (rounded down): wherever
    // that cut falls, the end of one region and the start of the next meet exactly.
    let tmp = Temp::new("frames");
    let signal = album(&tmp.0);
    let image = text(&tmp.at("image.wav"));
    let frame = |ms: u64| (ms * u64::from(RATE) / 1000) as usize;
    let region = |subsong: u32, start_ms: u64, end_ms: u64| TrackInfo {
        path: image.clone(),
        subsong,
        start_ms,
        end_ms: Some(end_ms),
        ..TrackInfo::default()
    };
    for cd in [
        1u64, 2, 3, 37, 74, 75, 76, 151, 152, 226, 299, 300, 301, 337, 374, 413,
    ] {
        let b = cd * 1000 / 75;
        // From the whole second before (an exact seek) to 40 ms after.
        let start = (b - 1) / 1000 * 1000;
        let (out, _) = play_pair(&region(1, start, b), &region(2, b, b + 40));
        let want = &signal[frame(start) * 2..frame(b + 40) * 2];
        assert_eq!(out.len(), want.len(), "CD frame {cd} ({b} ms)");
        let first_diff = out.iter().zip(want).position(|(g, s)| g != s);
        assert_eq!(first_diff, None, "CD frame {cd} ({b} ms)");
    }
}

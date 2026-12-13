//! Phase 6 acceptance: scanning 5,000 files ("5.000 dosya taraması"). Small silent
//! WAV files, most with RIFF LIST/INFO tags, are generated under the temp folder and
//! scanned into a temporary database, then scanned again unchanged, partly changed
//! and partly deleted, and searched. Nothing touches the user profile, the network or
//! an audio device.

use lorem::library::db::Db;
use lorem::library::query::compile;
use lorem::library::scan::{scan, Progress, ScanResult};
use lorem::library::track::TrackInfo;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ARTISTS: usize = 50;
const ALBUMS: usize = 10;
const TRACKS: u32 = 10;
const FILES: usize = ARTISTS * ALBUMS * TRACKS as usize;
const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;
const GENRES: [&str; 5] = ["Rock", "Jazz", "Anadolu Rock", "Pop", "Klasik"];

/// A temporary folder, removed on drop.
struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("lorem-libscan-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        Temp(dir)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone)]
struct Tags {
    title: String,
    artist: String,
    album: String,
    genre: &'static str,
    year: u32,
    track: u32,
}

/// One generated file.
struct Spec {
    path: PathBuf,
    tags: Option<Tags>,
}

impl Spec {
    fn text(&self) -> String {
        self.path.to_str().expect("utf-8 path").to_owned()
    }
}

fn artist_name(a: usize) -> String {
    if a == 0 {
        "Barış Işık".to_owned()
    } else {
        format!("Artist {a:02}")
    }
}

/// `lib\<artist>\<album>\[Disc 2\]NN Track.wav`; every fifth album has no tags.
fn generate(lib: &Path) -> Vec<Spec> {
    let mut out = Vec::with_capacity(FILES);
    for a in 0..ARTISTS {
        let artist = artist_name(a);
        for b in 0..ALBUMS {
            let album = format!("Album {b}");
            let dir = lib.join(&artist).join(&album);
            for t in 1..=TRACKS {
                let file = format!("{t:02} Track.wav");
                let path = if b == 3 && t > 5 {
                    dir.join("Disc 2").join(file)
                } else {
                    dir.join(file)
                };
                let tags = (b % 5 != 4).then(|| Tags {
                    title: if t == 7 {
                        "Gece Yarısı".to_owned()
                    } else {
                        format!("Song {a:02} {b} {t:02}")
                    },
                    artist: artist.clone(),
                    album: album.clone(),
                    genre: GENRES[(a + b) % GENRES.len()],
                    year: 1970 + ((a * ALBUMS + b) % 50) as u32,
                    track: t,
                });
                out.push(Spec { path, tags });
            }
        }
    }
    out
}

fn chunk(out: &mut Vec<u8>, id: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(id);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    if body.len() % 2 == 1 {
        out.push(0);
    }
}

/// A 5 ms silent 8 kHz mono 16-bit WAV with an optional LIST/INFO chunk.
fn wav_bytes(tags: Option<&Tags>) -> Vec<u8> {
    let mut fmt = Vec::new();
    for v in [1u16, 1] {
        fmt.extend_from_slice(&v.to_le_bytes()); // PCM, mono
    }
    for v in [8000u32, 16_000] {
        fmt.extend_from_slice(&v.to_le_bytes()); // rate, bytes per second
    }
    for v in [2u16, 16] {
        fmt.extend_from_slice(&v.to_le_bytes()); // block align, bits
    }
    let mut body = b"WAVE".to_vec();
    chunk(&mut body, b"fmt ", &fmt);
    chunk(&mut body, b"data", &[0; 80]);
    if let Some(tags) = tags {
        let mut info = b"INFO".to_vec();
        let year = tags.year.to_string();
        let track = tags.track.to_string();
        let items: [(&[u8; 4], &str); 6] = [
            (b"INAM", &tags.title),
            (b"IART", &tags.artist),
            (b"IPRD", &tags.album),
            (b"IGNR", tags.genre),
            (b"ICRD", &year),
            (b"IPRT", &track),
        ];
        for (id, value) in items {
            let mut text = value.as_bytes().to_vec();
            text.push(0);
            chunk(&mut info, id, &text);
        }
        chunk(&mut body, b"LIST", &info);
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn write_all(specs: &[Spec]) {
    for spec in specs {
        if let Some(dir) = spec.path.parent() {
            if !dir.is_dir() {
                std::fs::create_dir_all(dir).expect("folder");
            }
        }
        std::fs::write(&spec.path, wav_bytes(spec.tags.as_ref())).expect("write wav");
    }
}

fn secs(d: Duration) -> String {
    format!("{:.2} s", d.as_secs_f64())
}

/// Paths of the library tracks matching `query`.
fn found(db: &Db, query: &str) -> BTreeSet<String> {
    let q = compile(query, NOW).expect("compile");
    db.search(&q, None)
        .expect("search")
        .into_iter()
        .map(|(_, t)| t.path)
        .collect()
}

/// Paths of the present files whose tags satisfy `keep`.
fn expected(
    specs: &[Spec],
    gone: &BTreeSet<String>,
    keep: impl Fn(&Spec) -> bool,
) -> BTreeSet<String> {
    specs
        .iter()
        .filter(|s| !gone.contains(&s.text()) && keep(s))
        .map(Spec::text)
        .collect()
}

fn tagged(keep: impl Fn(&Tags) -> bool) -> impl Fn(&Spec) -> bool {
    move |s: &Spec| s.tags.as_ref().is_some_and(&keep)
}

fn albums(specs: &[Spec], gone: &BTreeSet<String>) -> u64 {
    let set: BTreeSet<(String, String)> = specs
        .iter()
        .filter(|s| !gone.contains(&s.text()))
        .filter_map(|s| s.tags.as_ref())
        .map(|t| (t.artist.clone(), t.album.clone()))
        .collect();
    set.len() as u64
}

fn check_track(t: &TrackInfo, spec: &Spec) {
    assert_eq!(t.path, spec.text());
    assert_eq!(
        (
            t.codec.as_str(),
            t.samplerate,
            t.channels,
            t.bits,
            t.lossless
        ),
        ("PCM", 8000, 1, 16, true),
        "{}",
        t.path
    );
    assert_eq!(t.duration_ms, 5, "{}", t.path);
    assert_eq!(t.size, wav_bytes(spec.tags.as_ref()).len() as u64);
    assert!(t.mtime > 0 && t.added == NOW, "{}", t.path);
    match &spec.tags {
        Some(tags) => {
            assert_eq!(
                (
                    t.title.as_str(),
                    t.artist.as_str(),
                    t.album.as_str(),
                    t.genre.as_str()
                ),
                (
                    tags.title.as_str(),
                    tags.artist.as_str(),
                    tags.album.as_str(),
                    tags.genre
                ),
                "{}",
                t.path
            );
            assert_eq!(
                (t.date.clone(), t.track_no),
                (tags.year.to_string(), tags.track)
            );
        }
        None => assert!(
            t.title.is_empty() && t.artist.is_empty() && t.album.is_empty() && t.date.is_empty(),
            "{t:?}"
        ),
    }
}

#[test]
fn scanning_5000_files() {
    let tmp = Temp::new("5000");
    let lib = tmp.0.join("lib");
    let mut specs = generate(&lib);
    assert_eq!(specs.len(), FILES);
    let started = Instant::now();
    write_all(&specs);
    println!("wrote {FILES} files in {}", secs(started.elapsed()));

    let db_path = tmp.0.join("data").join("library.db");
    let mut db = Db::open(&db_path).expect("open");
    assert!(db.fts_available());
    db.add_folder(lib.to_str().expect("utf-8"), true)
        .expect("add folder");
    let roots: Vec<PathBuf> = db
        .folders()
        .expect("folders")
        .into_iter()
        .map(|f| PathBuf::from(f.path))
        .collect();
    let cancel = AtomicBool::new(false);
    let none = BTreeSet::new();

    // First scan, with a second connection searching all along (as the UI does).
    let scanning = Arc::new(AtomicBool::new(true));
    let reader = {
        let scanning = Arc::clone(&scanning);
        let db_path = db_path.clone();
        std::thread::spawn(move || -> Result<(usize, u64), String> {
            let reader = Db::open(&db_path)?;
            let q = compile("baris", NOW).map_err(|e| e.to_string())?;
            let (mut rounds, mut last) = (0, 0);
            while scanning.load(Ordering::Relaxed) {
                let (tracks, _) = reader.counts()?;
                assert!(tracks >= last, "committed rows never disappear");
                last = tracks;
                reader.search_ids(&q, None)?;
                rounds += 1;
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok((rounds, last))
        })
    };
    let mut progress: Vec<Progress> = Vec::new();
    let started = Instant::now();
    let first = scan(&mut db, &roots, NOW, &cancel, &mut |p| progress.push(p));
    let first_time = started.elapsed();
    scanning.store(false, Ordering::Relaxed);
    let (rounds, _) = reader.join().expect("reader thread").expect("reader");
    let added = ScanResult {
        added: FILES,
        ..ScanResult::default()
    };
    assert_eq!(first, Ok(added));
    assert_eq!(
        progress.last(),
        Some(&Progress {
            done: FILES,
            total: FILES
        })
    );
    assert!(progress
        .windows(2)
        .all(|w| w[0].done <= w[1].done && w[0].total <= w[1].total));
    assert!(
        progress.len() >= FILES / 100,
        "{} progress reports",
        progress.len()
    );
    println!(
        "first scan: {} ({rounds} reader rounds meanwhile)",
        secs(first_time)
    );
    assert_eq!(db.counts(), Ok((FILES as u64, albums(&specs, &none))));

    // Every file's tags and properties arrived.
    let by_path: HashMap<String, &Spec> = specs.iter().map(|s| (s.text(), s)).collect();
    let all = compile("", NOW).expect("compile");
    let tracks = db.search(&all, Some(("path", false))).expect("search");
    assert_eq!(tracks.len(), FILES);
    for (_, t) in &tracks {
        check_track(t, by_path.get(&t.path).expect("generated file"));
    }
    let turkish = &specs[13];
    let (id, t) = db
        .track_by_path(&turkish.text(), 0)
        .expect("lookup")
        .expect("row");
    assert!(id > 0);
    check_track(&t, turkish);

    // Searches.
    let started = Instant::now();
    let cases: Vec<(&str, BTreeSet<String>)> = vec![
        (
            "baris",
            expected(&specs, &none, tagged(|t| t.artist == "Barış Işık")),
        ),
        (
            "IŞIK gece",
            expected(
                &specs,
                &none,
                tagged(|t| t.artist == "Barış Işık" && t.track == 7),
            ),
        ),
        (
            "genre IS jazz AND year GREATER 2000",
            expected(
                &specs,
                &none,
                tagged(|t| t.genre == "Jazz" && t.year > 2000),
            ),
        ),
        (
            "genre HAS rock",
            expected(&specs, &none, tagged(|t| t.genre.ends_with("Rock"))),
        ),
        (
            "path HAS \"disc 2\"",
            expected(&specs, &none, |s| s.text().contains(r"\Disc 2\")),
        ),
        (
            "title MISSING",
            expected(&specs, &none, |s| s.tags.is_none()),
        ),
        (
            "tracknumber IS 7 AND NOT artist IS \"barış ışık\"",
            expected(
                &specs,
                &none,
                tagged(|t| t.track == 7 && t.artist != "Barış Işık"),
            ),
        ),
    ];
    for (query, want) in &cases {
        assert!(!want.is_empty(), "{query}");
        assert_eq!(&found(&db, query), want, "{query}");
    }
    println!("{} searches: {}", cases.len(), secs(started.elapsed()));

    // Unchanged rescan: nothing is read again.
    let started = Instant::now();
    let again = scan(&mut db, &roots, NOW + 60, &cancel, &mut |_| {});
    let rescan_time = started.elapsed();
    let unchanged = ScanResult {
        unchanged: FILES,
        ..ScanResult::default()
    };
    assert_eq!(again, Ok(unchanged));
    println!("unchanged rescan: {}", secs(rescan_time));
    assert!(
        rescan_time < Duration::from_secs(20),
        "rescan took {rescan_time:?}"
    );

    // Twenty files get new tags (and a new size).
    let mut changed = Vec::new();
    for spec in specs.iter_mut().step_by(250) {
        let tags = spec.tags.as_mut().expect("a tagged file");
        tags.title = format!("Changed tune number {}", changed.len());
        std::fs::write(&spec.path, wav_bytes(Some(tags))).expect("rewrite");
        changed.push(spec.text());
    }
    assert_eq!(changed.len(), 20);
    let started = Instant::now();
    let r = scan(&mut db, &roots, NOW + 120, &cancel, &mut |_| {});
    let expect = ScanResult {
        updated: 20,
        unchanged: FILES - 20,
        ..ScanResult::default()
    };
    assert_eq!(r, Ok(expect));
    println!("rescan with 20 changed files: {}", secs(started.elapsed()));
    let retitled = found(&db, "changed tune");
    assert_eq!(retitled, changed.iter().cloned().collect());
    for path in &changed {
        let (_, t) = db.track_by_path(path, 0).expect("lookup").expect("row");
        assert_eq!(t.added, NOW, "first-seen time stays");
    }

    // A whole album folder and 90 more files are deleted.
    let album = lib.join("Artist 01").join("Album 0");
    std::fs::remove_dir_all(&album).expect("delete album");
    let mut gone: BTreeSet<String> = specs
        .iter()
        .filter(|s| s.path.starts_with(&album))
        .map(Spec::text)
        .collect();
    assert_eq!(gone.len(), 10);
    for spec in specs.iter().skip(3).step_by(53) {
        if gone.len() == 100 {
            break;
        }
        if gone.insert(spec.text()) {
            std::fs::remove_file(&spec.path).expect("delete file");
        }
    }
    assert_eq!(gone.len(), 100);
    let started = Instant::now();
    let r = scan(&mut db, &roots, NOW + 180, &cancel, &mut |_| {});
    let expect = ScanResult {
        unchanged: FILES - 100,
        missing: 100,
        ..ScanResult::default()
    };
    assert_eq!(r, Ok(expect));
    println!("rescan with 100 deleted files: {}", secs(started.elapsed()));
    assert_eq!(db.counts(), Ok((FILES as u64 - 100, albums(&specs, &gone))));
    for (query, _) in &cases {
        let want = match *query {
            "baris" => expected(&specs, &gone, tagged(|t| t.artist == "Barış Işık")),
            "title MISSING" => expected(&specs, &gone, |s| s.tags.is_none()),
            "path HAS \"disc 2\"" => expected(&specs, &gone, |s| s.text().contains(r"\Disc 2\")),
            _ => continue,
        };
        assert_eq!(found(&db, query), want, "{query}");
    }

    // Missing rows are purged after 30 days; the rest stays as it is.
    assert_eq!(db.purge_missing(NOW + 180 + 29 * DAY, 30), Ok(0));
    assert_eq!(db.purge_missing(NOW + 180 + 30 * DAY, 30), Ok(100));
    let r = scan(&mut db, &roots, NOW + 240, &cancel, &mut |_| {});
    let expect = ScanResult {
        unchanged: FILES - 100,
        ..ScanResult::default()
    };
    assert_eq!(r, Ok(expect));
    drop(db);
}

/// The database side of a 150,000-track library: writing rows the way a first scan
/// does, then searching (README: ≤ 50 ms per keystroke in release).
#[test]
#[ignore = "benchmark: cargo test --release --test library_scan -- --ignored --nocapture"]
fn benchmark_150k_rows() {
    const ROWS: usize = 150_000;
    const WORDS: [&str; 16] = [
        "love", "night", "rain", "fire", "blue", "dream", "road", "home", "gece", "ışık", "aşk",
        "yol", "deniz", "güneş", "yıldız", "rüya",
    ];
    let tmp = Temp::new("bench");
    let mut db = Db::open(&tmp.0.join("library.db")).expect("open");
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let started = Instant::now();
    let mut batch = Vec::with_capacity(500);
    for i in 0..ROWS {
        let artist = i / 30;
        let album = i / 10;
        batch.push(TrackInfo {
            path: format!(r"C:\Bench\Artist {artist:04}\Album {album:05}\{i:06}.flac"),
            title: format!("{} {} {i}", WORDS[next(16)], WORDS[next(16)]),
            artist: format!("{} Artist {artist}", WORDS[artist % 16]),
            album: format!("{} Album {album}", WORDS[album % 16]),
            genre: GENRES[artist % GENRES.len()].to_owned(),
            date: (1960 + artist % 60).to_string(),
            track_no: (i % 10 + 1) as u32,
            duration_ms: 200_000,
            codec: "FLAC".to_owned(),
            samplerate: 44_100,
            channels: 2,
            bits: 16,
            lossless: true,
            size: 30_000_000,
            mtime: NOW,
            ..TrackInfo::default()
        });
        if batch.len() == 500 {
            db.upsert_tracks(&batch, true).expect("upsert");
            batch.clear();
        }
    }
    println!("wrote {ROWS} rows in {}", secs(started.elapsed()));
    for i in (0..ROWS).step_by(7) {
        let key = format!(
            r"C:\Bench\Artist {:04}\Album {:05}\{i:06}.flac#0",
            i / 30,
            i / 10
        );
        if i % 3 == 0 {
            db.set_rating(&key, (i % 5 + 1) as u8).expect("rate");
        } else {
            db.record_play(&key, NOW - (i as i64)).expect("play");
        }
    }
    let queries = [
        "",
        "g",
        "ge",
        "gece",
        "gece ışık",
        "artist 12",
        "genre IS jazz AND year GREATER 2000",
        "rating GREATER 3",
        "playcount GREATER 0 AND \"last played\" DURING LAST 7 DAYS",
        "path HAS \"album 0042\"",
    ];
    let orders: [Option<(&str, bool)>; 3] = [None, Some(("title", false)), Some(("rating", true))];
    for query in queries {
        let q = compile(query, NOW).expect("compile");
        for order in orders {
            let started = Instant::now();
            let ids = db.search_ids(&q, order).expect("search");
            let took = started.elapsed();
            println!(
                "{:>9.1} ms  {:>6} rows  {query:?} {order:?}",
                took.as_secs_f64() * 1000.0,
                ids.len()
            );
        }
    }
    let started = Instant::now();
    let q = compile("gece", NOW).expect("compile");
    let rows = db.search(&q, None).expect("search");
    println!(
        "{:>9.1} ms  {:>6} full rows for \"gece\"",
        started.elapsed().as_secs_f64() * 1000.0,
        rows.len()
    );
    let started = Instant::now();
    println!("counts {:?} in {}", db.counts(), secs(started.elapsed()));
}

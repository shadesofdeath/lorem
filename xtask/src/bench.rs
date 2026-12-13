//! `bench-library [TRACKS] [--db FILE] [--no-bench] [--folder DIR]` (README §19: a
//! synthetic 150,000-row library without real files; times of the tree, the searches
//! and playlist scrolling).
//!
//! 1. Writes TRACKS (default 150,000) synthetic tracks — skewed artist / album counts,
//!    weighted genres and formats, years, compilations, multi-value tags, Turkish
//!    names — through the real library code (`Db::upsert_tracks`, 500 rows per
//!    transaction like the scanner) into a temporary `library.db`, then play counts
//!    and ratings for one track in seven.
//! 2. The library tree of every view: the database groups (`Db::tree_entries`), the
//!    tree build (`Tree::new`) and rebuild (`Tree::set_entries`, what every library
//!    change costs), search-box filters, and a node's tracks (`Db::tracks_for`).
//! 3. Library search queries as the dialog runs them (`query::compile` + `Db::search`,
//!    full rows), and turning a result into the dialog's list (track store + groups).
//! 4. Playlist scrolling through the real controller (`Controller::wheel`) and the real
//!    painting (`ui::paint::paint_main`) of a 1280×769 window into an offscreen
//!    (software) Direct2D bitmap, layouts A and B, over a 1,000- and a TRACKS-track
//!    playlist; layout B also draws the TRACKS-track library tree.
//!
//! 5. Column sorts: every sort field of the query language (and `random`) over the
//!    whole library and a word search, ids only (`Db::search_ids`, what a sorted
//!    autoplaylist or Library search column costs beyond the rows themselves) and full
//!    rows (`Db::search`); the median of `--runs` runs each.
//!
//! Each step also reports allocation calls and heap bytes: this binary installs the
//! counting allocator of `lorem::sys::alloc`. Times are only meaningful in release:
//! `cargo run --release -p xtask -- bench-library 150000`.
//!
//! * `--db FILE` writes (and keeps) the database at FILE instead of a temporary folder.
//! * `--no-bench` stops after writing it (`scripts/measure-ram.ps1` T2 / T3). The
//!   synthetic root is then not a library folder, so the application's start-up scan
//!   leaves the rows alone (their files do not exist).
//! * `--folder DIR` also registers DIR as a library folder (T3: scanned at start-up).
//! * `--sort-only` times only the column sorts (step 5); with `--db FILE` naming an
//!   existing database it opens (and migrates) that one instead of writing a new one.
//! * `--runs N` repeats each column sort N times (default 3) and reports the median.

use lorem::app::args::SnapshotOpts;
use lorem::app::model::PlayStatus;
use lorem::library::db::Db;
use lorem::library::query;
use lorem::library::store::TrackStore;
use lorem::library::track::TrackInfo;
use lorem::library::tree::{Entry, Pick, Tree, View};
use lorem::playlist::model::Playlist;
use lorem::sys::alloc::{self, Counting};
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::sys::window::Mods;
use lorem::ui::state::LayoutKind;
use lorem::ui::theme::ThemeMode;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[global_allocator]
static HEAP: Counting = Counting;

/// Root of the synthetic paths (never a real folder).
const ROOT: &str = r"Z:\Lorem Bench\Music";
/// "Now" of the generated data and queries: 2026-12-01.
const NOW: i64 = 1_796_083_200;
const DAY: i64 = 86_400;

// -- Deterministic random numbers ------------------------------------------------------

struct Rng(u64);

impl Rng {
    /// xorshift64*.
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }

    fn range(&mut self, lo: u32, hi: u32) -> u32 {
        lo + self.below((hi - lo + 1) as usize) as u32
    }

    /// Uniform in [0, 1).
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn chance(&mut self, percent: f64) -> bool {
        self.unit() * 100.0 < percent
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }

    /// Index into `weights`, each chosen in proportion to its weight.
    fn weighted(&mut self, weights: &[u32]) -> usize {
        let total: u32 = weights.iter().sum();
        let mut x = self.below(total.max(1) as usize) as u32;
        for (i, &w) in weights.iter().enumerate() {
            if x < w {
                return i;
            }
            x -= w;
        }
        weights.len().saturating_sub(1)
    }
}

// -- Vocabulary ---------------------------------------------------------------------------

const BAND_A: &[&str] = &[
    "Northern", "Quiet", "Glass", "Paper", "Silver", "Hollow", "Velvet", "Amber", "Iron", "Lunar",
    "Neon", "Crimson", "Electric", "Golden", "Wild", "Black", "White", "Blue", "Red", "Midnight",
    "Broken", "Lost", "Young", "Little", "Cold", "Bright", "Distant", "Echo", "Static", "Cosmic",
    "Analog", "Soft", "Pale", "Royal", "Secret", "Western", "Eastern", "Hidden", "Burning",
    "Frozen",
];
const BAND_B: &[&str] = &[
    "Static",
    "Engines",
    "Orchard",
    "Satellites",
    "Harbour",
    "Pines",
    "Signal",
    "Tides",
    "Lanterns",
    "Rivers",
    "Wolves",
    "Machines",
    "Parade",
    "Society",
    "Collective",
    "Ensemble",
    "Brothers",
    "Sisters",
    "Kids",
    "Hearts",
    "Ghosts",
    "Birds",
    "Lights",
    "Waves",
    "Mountains",
    "Cities",
    "Gardens",
    "Choir",
    "Orchestra",
    "Trio",
    "Quartet",
    "Union",
    "Club",
    "Circus",
    "Theory",
    "Project",
    "Season",
    "Atlas",
    "Republic",
    "Assembly",
];
const FIRST_NAMES: &[&str] = &[
    "Mara", "Ilse", "Halvard", "Aster", "Sela", "Kestrel", "Jonas", "Clara", "Elena", "Marco",
    "Yuki", "Amara", "Nadia", "Tomas", "Lena", "Ömer", "İlkay", "Şebnem", "Çağrı", "Gülşen",
    "Işıl", "Barış", "Ayşe", "Ümit", "Doğan", "Zeynep", "Emre", "Selin", "Kaan", "Oskar",
];
const LAST_NAMES: &[&str] = &[
    "Velden", "Corva", "Lane", "Moor", "Vane", "Meridian", "Berg", "Novak", "Rossi", "Tanaka",
    "Okafor", "Petrov", "Larsen", "Silva", "Işık", "Şahin", "Yıldız", "Çelik", "Öztürk", "Aydın",
    "Güneş", "Doğru", "Kaya", "Erdem", "Koç", "Arslan",
];
const WORDS: &[&str] = &[
    "Low",
    "Late",
    "Cold",
    "Open",
    "Bright",
    "Slow",
    "Golden",
    "Hidden",
    "Little",
    "Electric",
    "Radio",
    "Weather",
    "Fields",
    "Light",
    "Water",
    "Season",
    "Rooms",
    "Hours",
    "Maps",
    "Garden",
    "Signals",
    "Shores",
    "Night",
    "Rain",
    "Fire",
    "Blue",
    "Dream",
    "Road",
    "Home",
    "Heart",
    "Summer",
    "Winter",
    "Window",
    "City",
    "River",
    "Paper",
    "Glass",
    "Echo",
    "Static",
    "Silver",
    "Morning",
    "Evening",
    "Ghost",
    "Satellite",
    "Harbour",
    "Lantern",
    "Ocean",
    "Desert",
    "Highway",
    "Machine",
    "Love",
    "Song",
    "Letter",
    "Island",
    "Mirror",
    "Shadow",
    "Gece",
    "Işık",
    "Aşk",
    "Yol",
    "Deniz",
    "Güneş",
    "Yıldız",
    "Rüya",
    "Rüzgâr",
    "Şarkı",
    "Gönül",
    "Sevda",
    "Bahar",
    "Kış",
];
const CITIES: &[&str] = &[
    "Nordlys",
    "Montreux",
    "Budokan",
    "Red Rocks",
    "İstanbul",
    "Berlin",
    "Brixton",
    "Paris",
];
const GENRES: &[(&str, u32)] = &[
    ("Rock", 14),
    ("Pop", 12),
    ("Electronic", 9),
    ("Hip Hop", 7),
    ("Jazz", 6),
    ("Indie Rock", 6),
    ("Classical", 5),
    ("Alternative", 5),
    ("Metal", 5),
    ("Folk", 4),
    ("Soul", 3),
    ("R&B", 3),
    ("Blues", 3),
    ("Country", 3),
    ("Reggae", 2),
    ("Ambient", 2),
    ("Soundtrack", 2),
    ("Punk", 2),
    ("Funk", 2),
    ("Latin", 2),
    ("Techno", 2),
    ("House", 2),
    ("Singer-Songwriter", 2),
    ("Dream Pop", 1),
    ("Post-Rock", 1),
    ("World", 1),
    ("Drum & Bass", 1),
    ("Türk Halk Müziği", 1),
    ("Anadolu Rock", 1),
    ("Arabesk", 1),
];

/// A file format: codec, extension, bit rate range (kbps), rate, depth, weight.
struct Format {
    codec: &'static str,
    ext: &'static str,
    kbps: (u32, u32),
    rate: u32,
    bits: u16,
    weight: u32,
}

const FORMATS: &[Format] = &[
    Format {
        codec: "FLAC",
        ext: "flac",
        kbps: (750, 1100),
        rate: 44_100,
        bits: 16,
        weight: 50,
    },
    Format {
        codec: "FLAC",
        ext: "flac",
        kbps: (2200, 3200),
        rate: 96_000,
        bits: 24,
        weight: 8,
    },
    Format {
        codec: "FLAC",
        ext: "flac",
        kbps: (1300, 1700),
        rate: 48_000,
        bits: 24,
        weight: 4,
    },
    Format {
        codec: "MP3",
        ext: "mp3",
        kbps: (320, 320),
        rate: 44_100,
        bits: 0,
        weight: 18,
    },
    Format {
        codec: "MP3",
        ext: "mp3",
        kbps: (220, 260),
        rate: 44_100,
        bits: 0,
        weight: 10,
    },
    Format {
        codec: "AAC",
        ext: "m4a",
        kbps: (256, 256),
        rate: 44_100,
        bits: 0,
        weight: 7,
    },
    Format {
        codec: "Opus",
        ext: "opus",
        kbps: (128, 160),
        rate: 48_000,
        bits: 0,
        weight: 3,
    },
];

/// Characters Windows does not allow in file names.
fn safe(s: &str) -> String {
    s.chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect()
}

fn words(rng: &mut Rng, min: usize, max: usize) -> String {
    let n = min + rng.below(max - min + 1);
    let mut out = String::new();
    for i in 0..n {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(rng.pick(WORDS));
    }
    out
}

/// Distinct artist names: bands ("[The] A B") and people ("First Last").
fn artist_names(rng: &mut Rng, n: usize) -> Vec<String> {
    let mut used = HashSet::new();
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        let base = if rng.chance(55.0) {
            let the = if rng.chance(20.0) { "The " } else { "" };
            format!("{the}{} {}", rng.pick(BAND_A), rng.pick(BAND_B))
        } else {
            format!("{} {}", rng.pick(FIRST_NAMES), rng.pick(LAST_NAMES))
        };
        let mut name = base.clone();
        let mut k = 2;
        while !used.insert(lorem::library::query::fold(&name)) {
            name = format!("{base} {k}");
            k += 1;
        }
        out.push(name);
    }
    out
}

fn track_title(rng: &mut Rng, artists: &[String]) -> String {
    let mut t = words(rng, 1, 4);
    let roll = rng.unit() * 100.0;
    if roll < 3.0 {
        t.push_str(" (Live)");
    } else if roll < 6.0 {
        t.push_str(&format!(" (feat. {})", artists[rng.below(artists.len())]));
    } else if roll < 8.0 {
        t.push_str(" (Remastered 2011)");
    } else if roll < 10.0 {
        t.push_str(" (Radio Edit)");
    }
    t
}

fn album_title(rng: &mut Rng) -> String {
    let mut t = words(rng, 1, 3);
    let roll = rng.unit() * 100.0;
    if roll < 4.0 {
        t.push_str(" (Deluxe Edition)");
    } else if roll < 7.0 {
        t = format!("Live at {}", rng.pick(CITIES));
    } else if roll < 10.0 {
        t.push_str(&format!(" Vol. {}", rng.range(2, 4)));
    }
    t
}

/// The synthetic library: `n` tracks, album by album, in a deterministic order.
fn generate(n: usize) -> Vec<TrackInfo> {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    // ~2.6 albums of ~12 tracks per album artist (Pareto: most have one or two albums,
    // a few dozens); the pool is larger, the rest appear as guests and on compilations.
    let artists = artist_names(&mut rng, (n / 25).max(10));
    let genre_weights: Vec<u32> = GENRES.iter().map(|g| g.1).collect();
    let format_weights: Vec<u32> = FORMATS.iter().map(|f| f.weight).collect();
    let mut out = Vec::with_capacity(n);
    let mut folders = HashSet::new();
    let mut a = 0usize;
    while out.len() < n {
        let artist = &artists[a % artists.len()];
        let round = a / artists.len();
        a += 1;
        let genre = GENRES[rng.weighted(&genre_weights)].0;
        // Career start: skewed towards recent decades.
        let start = 1955 + (rng.unit().powf(0.6) * 65.0) as u32;
        let albums = ((1.0 - rng.unit()).powf(-1.0 / 1.6) as usize).clamp(1, 40);
        let mut titles = HashSet::new();
        for _ in 0..albums {
            if out.len() >= n {
                break;
            }
            let compilation = rng.chance(5.0);
            let mut album = album_title(&mut rng);
            if round > 0 {
                album.push_str(&format!(" {}", round + 1));
            }
            while !titles.insert(album.clone()) {
                album.push_str(" II");
            }
            let year = (start + rng.range(0, 20)).min(2026);
            let date = if rng.chance(30.0) {
                format!("{year}-{:02}-{:02}", rng.range(1, 12), rng.range(1, 28))
            } else {
                year.to_string()
            };
            let album_genre = if rng.chance(2.0) {
                String::new()
            } else if rng.chance(7.0) {
                format!("{genre}; {}", GENRES[rng.weighted(&genre_weights)].0)
            } else {
                genre.to_string()
            };
            let f = &FORMATS[rng.weighted(&format_weights)];
            let discs = if rng.chance(8.0) { 2 } else { 1 };
            let per_disc = 3 + rng.range(1, 8) + rng.range(1, 8);
            let album_artist = if compilation {
                "Various Artists".to_string()
            } else {
                String::new()
            };
            let mut folder = format!(
                "{ROOT}\\{}\\{year} - {}",
                safe(if compilation {
                    "Various Artists"
                } else {
                    artist
                }),
                safe(&album)
            );
            // Compilations of the same name and year get their own folder.
            let base = folder.clone();
            let mut k = 2;
            while !folders.insert(folder.to_lowercase()) {
                folder = format!("{base} ({k})");
                k += 1;
            }
            let has_rg = rng.chance(60.0);
            let album_gain = -(rng.unit() * 10.0) as f32;
            let has_art = rng.chance(85.0);
            let mtime = NOW - 10 * 365 * DAY + rng.below(10 * 365) as i64 * DAY;
            for disc in 1..=discs {
                for no in 1..=per_disc {
                    if out.len() >= n {
                        break;
                    }
                    let title = track_title(&mut rng, &artists);
                    let track_artist = if compilation {
                        artists[rng.below(artists.len())].clone()
                    } else if rng.chance(3.0) {
                        format!("{artist}; {}", artists[rng.below(artists.len())])
                    } else {
                        artist.clone()
                    };
                    // ~4 minutes, 1.5 to 10.
                    let secs = 90 + (0..4).map(|_| rng.below(128)).sum::<usize>() as u64;
                    let kbps = rng.range(f.kbps.0, f.kbps.1);
                    let sub = if discs > 1 {
                        format!("\\CD{disc}")
                    } else {
                        String::new()
                    };
                    out.push(TrackInfo {
                        path: format!("{folder}{sub}\\{no:02} {}.{}", safe(&title), f.ext),
                        title,
                        artist: track_artist,
                        album_artist: album_artist.clone(),
                        album: album.clone(),
                        date: date.clone(),
                        genre: album_genre.clone(),
                        comment: if rng.chance(4.0) {
                            "Ripped from the original CD".into()
                        } else {
                            String::new()
                        },
                        track_no: no,
                        track_total: per_disc,
                        disc_no: if discs > 1 { disc } else { 0 },
                        disc_total: if discs > 1 { discs } else { 0 },
                        duration_ms: secs * 1000 + rng.below(1000) as u64,
                        codec: f.codec.to_string(),
                        bitrate: kbps,
                        samplerate: f.rate,
                        channels: 2,
                        bits: f.bits,
                        lossless: f.bits > 0,
                        size: u64::from(kbps) * 125 * secs,
                        mtime,
                        added: mtime + rng.below(30) as i64 * DAY,
                        rg_track_gain: has_rg.then(|| -(rng.unit() * 12.0) as f32),
                        rg_track_peak: has_rg.then(|| 0.5 + rng.unit() as f32 * 0.5),
                        rg_album_gain: has_rg.then_some(album_gain),
                        rg_album_peak: has_rg.then_some(0.99),
                        has_art,
                        has_lyrics: rng.chance(8.0),
                        ..TrackInfo::default()
                    });
                }
            }
        }
    }
    out
}

// -- Measuring ------------------------------------------------------------------------------

/// Time, allocation calls and heap of one step.
struct Measured {
    ms: f64,
    allocs: u64,
    /// Heap growth at the step's peak over its start.
    peak_mib: f64,
    /// Heap still held after the step (what its result keeps).
    kept_mib: f64,
}

fn mib(bytes: i64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn measure<T>(f: impl FnOnce() -> T) -> (T, Measured) {
    alloc::reset_peak();
    let before = alloc::stats();
    let started = Instant::now();
    let value = f();
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    let after = alloc::stats();
    let m = Measured {
        ms,
        allocs: after.allocs - before.allocs,
        peak_mib: mib(after.peak as i64 - before.current as i64),
        kept_mib: mib(after.current as i64 - before.current as i64),
    };
    (value, m)
}

/// `f` measured `runs` times (at least once): its last value, the run with the median
/// time and the fastest and slowest times in ms.
fn measure_median<T>(
    runs: usize,
    mut f: impl FnMut() -> Result<T, String>,
) -> Result<(T, Measured, f64, f64), String> {
    let mut all = Vec::with_capacity(runs.max(1));
    let mut last = None;
    for _ in 0..runs.max(1) {
        let (value, m) = measure(&mut f);
        last = Some(value?);
        all.push(m);
    }
    all.sort_by(|a, b| a.ms.total_cmp(&b.ms));
    let (lo, hi) = (all[0].ms, all[all.len() - 1].ms);
    let median = all.swap_remove(all.len() / 2);
    let value = last.ok_or("no run")?;
    Ok((value, median, lo, hi))
}

struct Table {
    rows: Vec<[String; 6]>,
}

impl Table {
    fn new() -> Table {
        Table { rows: Vec::new() }
    }

    fn add(&mut self, step: &str, detail: impl Into<String>, m: &Measured) {
        let row = [
            step.to_string(),
            detail.into(),
            format!("{:.1}", m.ms),
            m.allocs.to_string(),
            format!("{:.2}", m.peak_mib),
            format!("{:.2}", m.kept_mib),
        ];
        println!(
            "{:<44} {:>20} {:>10} ms {:>10} allocs {:>8} MiB peak {:>8} MiB kept",
            row[0], row[1], row[2], row[3], row[4], row[5]
        );
        self.rows.push(row);
    }

    fn add_frames(&mut self, step: &str, frames: &[Duration], allocs: u64, peak_mib: f64) {
        let mut ms: Vec<f64> = frames.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
        ms.sort_by(|a, b| a.total_cmp(b));
        let n = ms.len().max(1);
        let avg = ms.iter().sum::<f64>() / n as f64;
        let p95 = ms.get((n * 95 / 100).min(n - 1)).copied().unwrap_or(0.0);
        let max = ms.last().copied().unwrap_or(0.0);
        let row = [
            step.to_string(),
            format!("{} frames, p95 {p95:.1}, max {max:.1}", ms.len()),
            format!("{avg:.2}"),
            (allocs / n as u64).to_string(),
            format!("{peak_mib:.2}"),
            String::new(),
        ];
        println!(
            "{:<44} {:>20} {:>10} ms/frame {:>6} allocs/frame {:>8} MiB peak",
            row[0], row[1], row[2], row[3], row[4]
        );
        self.rows.push(row);
    }

    /// A row with only a description (a breakdown of the row before).
    fn add_note(&mut self, step: &str, detail: String) {
        println!("{step:<44} {detail}");
        self.rows.push([
            step.trim().to_string(),
            detail,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ]);
    }

    /// The table again, as Markdown (for PROGRESS.md).
    fn print_markdown(&self) {
        println!();
        println!("| Step | Detail | ms | Allocations | Peak MiB | Kept MiB |");
        println!("|---|---|---:|---:|---:|---:|");
        for r in &self.rows {
            println!(
                "| {} | {} | {} | {} | {} | {} |",
                r[0], r[1], r[2], r[3], r[4], r[5]
            );
        }
    }
}

// -- The benchmark --------------------------------------------------------------------------

struct Options {
    tracks: usize,
    db: Option<PathBuf>,
    bench: bool,
    folders: Vec<PathBuf>,
    sort_only: bool,
    runs: usize,
}

fn parse(rest: &[String]) -> Result<Options, String> {
    let mut o = Options {
        tracks: 150_000,
        db: None,
        bench: true,
        folders: Vec::new(),
        sort_only: false,
        runs: 3,
    };
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--db" => o.db = Some(PathBuf::from(it.next().ok_or("--db needs a file")?)),
            "--no-bench" => o.bench = false,
            "--folder" => o
                .folders
                .push(PathBuf::from(it.next().ok_or("--folder needs a folder")?)),
            "--sort-only" => o.sort_only = true,
            "--runs" => {
                o.runs = it
                    .next()
                    .and_then(|n| n.parse().ok())
                    .filter(|&n| n > 0)
                    .ok_or("--runs needs a positive number")?;
            }
            n if n.parse::<usize>().is_ok() => o.tracks = n.parse().unwrap_or(150_000),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if o.tracks == 0 {
        return Err("the library needs at least one track".into());
    }
    Ok(o)
}

/// Writes the library: rows, statistics, library folders. Returns the open database.
fn write_library(
    path: &Path,
    tracks: &[TrackInfo],
    o: &Options,
    table: &mut Table,
) -> Result<Db, String> {
    let (db, m) = measure(|| -> Result<Db, String> {
        let mut db = Db::open(path)?;
        for chunk in tracks.chunks(lorem::library::scan::BATCH) {
            db.upsert_tracks(chunk, true)?;
        }
        Ok(db)
    });
    let db = db?;
    table.add(
        "write rows (upsert, 500 per transaction)",
        format!("{} rows", tracks.len()),
        &m,
    );
    let (r, m) = measure(|| -> Result<usize, String> {
        let mut n = 0;
        for (i, t) in tracks.iter().enumerate().step_by(7) {
            let key = t.key();
            if i % 3 == 0 {
                db.set_rating(&key, (i % 5 + 1) as u8)?;
            } else {
                db.record_play(&key, NOW - (i as i64 % 400) * DAY)?;
            }
            n += 1;
        }
        Ok(n)
    });
    table.add(
        "write statistics (plays, ratings)",
        format!("{} keys", r?),
        &m,
    );
    if o.bench {
        db.add_folder(ROOT, false)?;
    }
    for f in &o.folders {
        db.add_folder(&f.to_string_lossy(), true)?;
    }
    db.checkpoint()?;
    Ok(db)
}

/// Times the tree of every view; returns the Artist › Album groups.
fn bench_tree(db: &Db, table: &mut Table) -> Result<Vec<Entry>, String> {
    let mut artist_entries = None;
    for view in View::ALL {
        let label = view.key();
        let (entries, m) = measure(|| db.tree_entries(view));
        let entries = entries?;
        table.add(
            &format!("tree {label}: database groups"),
            format!("{} groups", entries.len()),
            &m,
        );
        let (mut tree, m) = measure(|| Tree::new(view, &entries, &[]));
        table.add(
            &format!("tree {label}: build"),
            format!("{} rows open", tree.row_count()),
            &m,
        );
        let ((), m) = measure(|| tree.set_entries(view, &entries, &[]));
        table.add(&format!("tree {label}: rebuild (library change)"), "", &m);
        if view == View::ArtistAlbum {
            for text in ["a", "lig", "ışık", "zzz"] {
                let ((), m) = measure(|| tree.set_filter(text));
                table.add(
                    &format!("tree filter \"{text}\""),
                    format!("{} rows", tree.row_count()),
                    &m,
                );
            }
            let ((), m) = measure(|| tree.set_filter(""));
            table.add(
                "tree filter cleared",
                format!("{} rows", tree.row_count()),
                &m,
            );
            // The first artist's tracks, then every track (All Music).
            let artist = tree.row_pick(1);
            for (name, pick) in [("artist", artist), ("All Music", Some(Pick::All))] {
                let Some(pick) = pick else {
                    continue;
                };
                let (rows, m) = measure(|| db.tracks_for(&pick));
                let rows = rows?;
                table.add(
                    &format!("tree node tracks: {name}"),
                    format!("{} tracks", rows.len()),
                    &m,
                );
                if name == "All Music" {
                    let keys: Vec<String> = rows.iter().map(|(_, t)| t.key()).collect();
                    drop(rows);
                    let (stats, m) = measure(|| db.stats_for(&keys));
                    table.add(
                        "statistics of All Music (stats_for)",
                        format!("{} found", stats?.len()),
                        &m,
                    );
                }
            }
            artist_entries = Some(entries);
        }
    }
    artist_entries.ok_or_else(|| "no Artist › Album groups".to_string())
}

const QUERIES: [&str; 12] = [
    "",
    "a",
    "lo",
    "love",
    "gece ışık",
    "artist HAS night",
    "genre IS jazz AND year GREATER 2000",
    "rating GREATER 3",
    "playcount GREATER 0 AND \"last played\" DURING LAST 7 DAYS",
    "path HAS \"live at\"",
    "codec IS flac AND samplerate GREATER 48000",
    "NOT genre PRESENT",
];

fn bench_search(db: &Db, table: &mut Table) -> Result<(), String> {
    for q in QUERIES {
        let (rows, m) = measure(|| -> Result<Vec<TrackInfo>, String> {
            let compiled = query::compile(q, NOW).map_err(|e| e.to_string())?;
            Ok(db
                .search(&compiled, None)?
                .into_iter()
                .map(|(_, t)| t)
                .collect())
        });
        let rows = rows?;
        table.add(&format!("search {q:?}"), format!("{} rows", rows.len()), &m);
    }
    // Sorted by a column, as the dialog's header does.
    for (q, order) in [("", ("title", false)), ("love", ("rating", true))] {
        let (rows, m) = measure(|| -> Result<usize, String> {
            let compiled = query::compile(q, NOW).map_err(|e| e.to_string())?;
            Ok(db.search(&compiled, Some(order))?.len())
        });
        table.add(
            &format!(
                "search {q:?} by {} {}",
                order.0,
                if order.1 { "desc" } else { "asc" }
            ),
            format!("{} rows", rows?),
            &m,
        );
    }
    // Every track into the dialog's list: a track store and its group cache.
    let compiled = query::compile("", NOW).map_err(|e| e.to_string())?;
    let all: Vec<TrackInfo> = db
        .search(&compiled, None)?
        .into_iter()
        .map(|(_, t)| t)
        .collect();
    let n = all.len();
    let (model, m) = measure(move || {
        let mut model = lorem::app::model::Model::new();
        let mut store = TrackStore::new();
        let ids: Vec<u32> = all.into_iter().map(|t| store.upsert(t)).collect();
        model.store = store;
        model.playlists = vec![Playlist::with_items("Library Search", ids)];
        model
    });
    table.add(
        "search results → list (track store)",
        format!("{n} tracks"),
        &m,
    );
    let fmt = lorem::ui::state::UiState::new(ThemeMode::Light, Default::default()).group_format;
    let (cache, m) = measure(|| lorem::ui::state::build_cache(&model, 0, &fmt, 19, 22));
    table.add(
        "search results → list (group cache)",
        format!("{} groups", cache.titles.len()),
        &m,
    );
    drop((model, cache));
    // What the dialog gets instead since Faz 17: ids, headers and the first rows
    // (the rest are read as they are shown, at most 512 kept).
    for q in ["", "a"] {
        let (r, m) = measure(|| lorem::app::library::read_search(db, q, None, &fmt, None));
        let r = r?;
        let rows = r.rows.len();
        let fmt = &fmt;
        let (cache, m2) = measure(move || {
            lorem::ui::state::cache_from_groups(&r.groups, r.titles, fmt, 0, 19, 22)
        });
        table.add(
            &format!("search {q:?} → dialog (ids, headers, first rows)"),
            format!("{rows} of {} rows", cache.groups.total_items),
            &m,
        );
        table.add(
            &format!("search {q:?} → dialog list (group cache)"),
            format!("{} groups", cache.titles.len()),
            &m2,
        );
    }
    Ok(())
}

/// Step 5: every sort field (and `random`) over the whole library ("") and a word
/// search ("a"), ids only, then the whole library as full rows; the median of `runs`.
fn bench_sorts(db: &Db, runs: usize, table: &mut Table) -> Result<(), String> {
    let fields = || query::FIELD_NAMES.into_iter().chain(["random"]);
    let mut cases: Vec<(&str, &str, bool, bool)> = Vec::new();
    for (q, directions) in [("", &[false, true][..]), ("a", &[false][..])] {
        for field in fields() {
            for &descending in directions {
                cases.push((q, field, descending, false));
            }
        }
    }
    // Full rows: what an autoplaylist reads; first unsorted, for the difference.
    cases.push(("", "", false, true));
    for field in fields() {
        cases.push(("", field, false, true));
    }
    for (q, field, descending, rows) in cases {
        let compiled = query::compile(q, NOW).map_err(|e| e.to_string())?;
        let order = (!field.is_empty()).then_some((field, descending));
        let (n, m, lo, hi) = measure_median(runs, || {
            if rows {
                Ok(db.search(&compiled, order)?.len())
            } else {
                Ok(db.search_ids(&compiled, order)?.len())
            }
        })?;
        let by = match order {
            Some((f, d)) => format!(" by {f} {}", if d { "desc" } else { "asc" }),
            None => String::new(),
        };
        let what = if rows { "rows" } else { "ids" };
        table.add(
            &format!("sort {what} {q:?}{by}"),
            format!("{n} {what}, {lo:.1}–{hi:.1}"),
            &m,
        );
    }
    Ok(())
}

/// A controller with the window at 1280×769 in `layout`, one playlist of `tracks` and
/// (layout B) the library tree of `tree`.
fn controller(
    gfx: &Gfx,
    layout: LayoutKind,
    tracks: &[TrackInfo],
    tree: Option<&[Entry]>,
) -> lorem::app::controller::Controller {
    let opts = SnapshotOpts {
        layout,
        fixture: false,
        state: PlayStatus::Stopped,
        ..SnapshotOpts::default()
    };
    let mut ctl = lorem::ui::snapshot::controller(gfx, &opts);
    let mut store = TrackStore::new();
    let ids: Vec<u32> = tracks.iter().cloned().map(|t| store.upsert(t)).collect();
    ctl.m.store = store;
    ctl.m.playlists = vec![Playlist::with_items("Bench", ids)];
    ctl.m.active = 0;
    if let Some(entries) = tree {
        ctl.u.tree = Tree::new(View::ArtistAlbum, entries, &[]);
    }
    ctl.u.invalidate_lists();
    ctl
}

fn bench_scroll(
    gfx: &Gfx,
    tracks: &[TrackInfo],
    tree: &[Entry],
    table: &mut Table,
) -> Result<(), String> {
    let (w, h) = (1280, 769);
    let target = gfx
        .bitmap_target(w as u32, h as u32)
        .map_err(|e| e.to_string())?;
    let small = &tracks[..tracks.len().min(1000)];
    for layout in [LayoutKind::Classic, LayoutKind::Advanced] {
        let name = if layout == LayoutKind::Classic {
            "A"
        } else {
            "B"
        };
        for list in [small, tracks] {
            let b_tree = (layout == LayoutKind::Advanced).then_some(tree);
            let (mut ctl, m) = measure(|| {
                let mut ctl = controller(gfx, layout, list, b_tree);
                ctl.layout(gfx, w, h);
                ctl
            });
            table.add(
                &format!("playlist {name} {}: load + group + layout", list.len()),
                "",
                &m,
            );
            let rows = ctl.f.rows;
            let (x, y) = (rows.x + rows.w / 2, rows.y + rows.h / 2);
            let max = ctl.max_scroll();
            let mut frames = Vec::new();
            // Input (wheel or thumb jump, effects), group cache check, painting.
            let mut phases = [Duration::ZERO; 3];
            let mut paint_err = None;
            alloc::reset_peak();
            let before = alloc::stats();
            // Wheel notches from three places, then thumb jumps all over the list.
            let mut step = |ctl: &mut lorem::app::controller::Controller, jump: Option<i64>| {
                let started = Instant::now();
                match jump {
                    Some(pos) => {
                        if let Some(p) = ctl.m.active_playlist_mut() {
                            p.scroll_y = pos;
                        }
                    }
                    None => ctl.wheel(gfx, -120, x, y, Mods::NONE),
                }
                let _ = ctl.take_effects();
                let input = started.elapsed();
                ctl.u.prepare(&ctl.m);
                let prepared = started.elapsed();
                if let Err(e) = target.draw(gfx, |c| {
                    lorem::ui::paint::paint_main(c, &ctl.m, &ctl.u, &ctl.f)
                }) {
                    paint_err = Some(e.to_string());
                }
                let done = started.elapsed();
                phases[0] += input;
                phases[1] += prepared - input;
                phases[2] += done - prepared;
                frames.push(done);
            };
            for start in [0, max / 2, max.saturating_sub(10_000)] {
                if let Some(p) = ctl.m.active_playlist_mut() {
                    p.scroll_y = start;
                }
                for _ in 0..100 {
                    step(&mut ctl, None);
                }
            }
            let mut rng = Rng(42);
            for _ in 0..100 {
                let pos = rng.below(max.max(1) as usize) as i64;
                step(&mut ctl, Some(pos));
            }
            let after = alloc::stats();
            if let Some(e) = paint_err {
                return Err(format!("paint: {e}"));
            }
            table.add_frames(
                &format!("scroll {name} {} (wheel + jumps, paint)", list.len()),
                &frames,
                after.allocs - before.allocs,
                mib(after.peak as i64 - before.current as i64),
            );
            // Where a frame's time goes; the status bar summary (`46 tracks | 3:37:23`)
            // is computed for the layout and again for the painting.
            let n = frames.len().max(1) as f64;
            let per = |d: Duration| d.as_secs_f64() * 1000.0 / n;
            let (_, status) = measure(|| {
                for _ in 0..20 {
                    std::hint::black_box(lorem::ui::fmt::status_right(&ctl.m));
                }
            });
            table.add_note(
                &format!("  frame phases {name} {}", list.len()),
                format!(
                    "input {:.2}, groups {:.2}, paint {:.2} ms; status text {:.2} ms",
                    per(phases[0]),
                    per(phases[1]),
                    per(phases[2]),
                    status.ms / 20.0
                ),
            );
        }
    }
    Ok(())
}

pub fn run(_root: &Path, rest: &[String]) -> Result<(), String> {
    let o = parse(rest)?;
    if cfg!(debug_assertions) && o.bench {
        println!(
            "note: debug build, times are not representative \
             (cargo run --release -p xtask -- bench-library {})",
            o.tracks
        );
    }
    let temp = std::env::temp_dir().join(format!("lorem-bench-{}", std::process::id()));
    let path = match &o.db {
        Some(p) => p.clone(),
        None => temp.join("library.db"),
    };
    let mut table = Table::new();
    if o.sort_only && path.exists() {
        let (db, m) = measure(|| Db::open(&path));
        let db = db?;
        table.add("open (and migrate) database", "", &m);
        bench_sorts(&db, o.runs, &mut table)?;
        table.print_markdown();
        return Ok(());
    }
    if path.exists() {
        return Err(format!("{} exists already", path.display()));
    }
    let (tracks, m) = measure(|| generate(o.tracks));
    table.add(
        "generate synthetic tracks (memory)",
        format!("{} tracks", tracks.len()),
        &m,
    );
    let result = (|| -> Result<(), String> {
        let db = write_library(&path, &tracks, &o, &mut table)?;
        if !o.bench {
            println!("{} tracks written to {}", tracks.len(), path.display());
            return Ok(());
        }
        drop(db);
        let (db, m) = measure(|| Db::open(&path));
        let db = db?;
        table.add("open database", "", &m);
        if o.sort_only {
            bench_sorts(&db, o.runs, &mut table)?;
            table.print_markdown();
            return Ok(());
        }
        let (counts, m) = measure(|| db.counts());
        let (t, a) = counts?;
        table.add("counts (tracks, albums)", format!("{t} / {a}"), &m);
        let tree = bench_tree(&db, &mut table)?;
        bench_search(&db, &mut table)?;
        bench_sorts(&db, o.runs, &mut table)?;
        // Playlists in library order (album groups), as the tree / a search sends them.
        let compiled = query::compile("", NOW).map_err(|e| e.to_string())?;
        let ordered: Vec<TrackInfo> = db
            .search(&compiled, None)?
            .into_iter()
            .map(|(_, t)| t)
            .collect();
        drop(db);
        drop(tracks);
        let _com = ComGuard::mta();
        let gfx = Gfx::new().map_err(|e| e.to_string())?;
        bench_scroll(&gfx, &ordered, &tree, &mut table)?;
        table.print_markdown();
        Ok(())
    })();
    if o.db.is_none() {
        let _ = std::fs::remove_dir_all(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_library_is_varied_and_deterministic() {
        let a = generate(2_000);
        assert_eq!(a.len(), 2_000);
        assert_eq!(a, generate(2_000));
        let artists: HashSet<&str> = a.iter().map(|t| t.album_artist_or_artist()).collect();
        let albums: HashSet<(&str, &str)> = a
            .iter()
            .map(|t| (t.album_artist_or_artist(), t.album.as_str()))
            .collect();
        assert!(artists.len() > 20, "{} artists", artists.len());
        assert!(albums.len() > 100, "{} albums", albums.len());
        assert!(a.iter().any(|t| t.album_artist == "Various Artists"));
        assert!(a.iter().any(|t| t.artist.contains("; ")));
        assert!(a.iter().any(|t| t.codec == "MP3") && a.iter().any(|t| t.codec == "FLAC"));
        assert!(a
            .iter()
            .all(|t| t.path.starts_with(ROOT) && t.duration_ms >= 90_000));
        let paths: HashSet<String> = a.iter().map(|t| t.path.to_lowercase()).collect();
        assert_eq!(paths.len(), a.len(), "paths are unique");
    }

    #[test]
    fn options() {
        let o = parse(&["2000".into(), "--no-bench".into()]).expect("parse");
        assert_eq!(o.tracks, 2000);
        assert!(!o.bench);
        assert!(!o.sort_only);
        assert_eq!(o.runs, 3);
        let o = parse(&["--sort-only".into(), "--runs".into(), "5".into()]).expect("parse");
        assert!(o.sort_only);
        assert_eq!(o.runs, 5);
        assert!(parse(&["--runs".into(), "0".into()]).is_err());
        assert!(parse(&["--what".into()]).is_err());
        assert!(parse(&["0".into()]).is_err());
    }
}

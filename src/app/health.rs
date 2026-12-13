//! Library health center (Faz 23): runs the `health` engine for the window.
//!
//! * **Quick checks** ([`HealthScan::start`]): duplicates and album tag
//!   consistency over every library track, in under a second for a large
//!   library, plus the cached results of earlier file checks that still match
//!   their file (size and modification time).
//! * **File checks** ([`FileCheck::start`]): every file not checked yet is
//!   decoded once (decode test, transcode detection, FLAC checksum, dynamic
//!   range) on worker threads; the results go to `health.tsv` in the cache
//!   folder, so a later check only reads new or changed files.
//!
//! The window turns tracks, quick findings and file results into its lists
//! with [`findings`]. Everything here is data; the texts are the window's.

use crate::health::consistency::{self, AlbumGroup, ConsistencyOptions, IssueKind};
use crate::health::duplicates::{self, DuplicateOptions};
use crate::health::lossless::Verdict;
use crate::health::verify::{IssueKind as DecodeIssueKind, Md5Check};
use crate::health::{analyze, Checks, HealthError, TrackRecord};
use crate::library::track::TrackInfo;
use crate::sys::window::Poster;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, UNIX_EPOCH};

/// `WM_APP` offset of the health center's wake-ups.
pub const APP_HEALTH: u32 = 12;
/// `Library::tree_tracks` requests of the health center use numbers from here
/// (the tree's own requests count up from 1).
pub const HEALTH_SEQ: u64 = 1 << 62;
const CACHE_HEADER: &str = "# Lorem health cache 1";
const PROGRESS_EVERY: Duration = Duration::from_millis(150);

/// The window's categories, in its order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Category {
    Duplicates,
    MissingTags,
    AlbumTags,
    Gaps,
    Covers,
    Broken,
    Transcoded,
    Checksum,
    DynamicRange,
}

impl Category {
    pub const ALL: [Category; 9] = [
        Category::Duplicates,
        Category::MissingTags,
        Category::AlbumTags,
        Category::Gaps,
        Category::Covers,
        Category::Broken,
        Category::Transcoded,
        Category::Checksum,
        Category::DynamicRange,
    ];

    /// Found by the file checks (decoding), not from the tags.
    pub fn needs_files(self) -> bool {
        matches!(
            self,
            Category::Broken | Category::Transcoded | Category::Checksum | Category::DynamicRange
        )
    }
}

/// What went wrong while decoding a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Damage {
    /// A packet failed to decode and was skipped (a dropout).
    Corrupt,
    /// Audio lost to damage (frames dropped by the reader).
    MissingAudio,
    /// Reading stopped with an error before the end.
    Stopped,
    /// The audio ends before the length the file states.
    Truncated,
}

impl Damage {
    fn key(self) -> &'static str {
        match self {
            Damage::Corrupt => "corrupt",
            Damage::MissingAudio => "missing",
            Damage::Stopped => "stopped",
            Damage::Truncated => "truncated",
        }
    }

    fn parse(s: &str) -> Option<Damage> {
        [
            Damage::Corrupt,
            Damage::MissingAudio,
            Damage::Stopped,
            Damage::Truncated,
        ]
        .into_iter()
        .find(|d| d.key() == s)
    }
}

/// A file that cannot be played as it is.
#[derive(Clone, Debug, PartialEq)]
pub enum FileProblem {
    /// It cannot be opened or decoded at all: the decoder's short reason
    /// (`file not found`, `unsupported format`, …).
    Unreadable(String),
    /// It decodes with problems: the first one and how many there are.
    Damaged {
        kind: Damage,
        at_ms: u64,
        count: u32,
    },
}

/// The transcode check's answer.
#[derive(Clone, Debug, PartialEq)]
pub enum SpectrumResult {
    /// Not checked (lossy file, low sample rate, too short).
    NotChecked,
    Genuine,
    /// A brick wall just below the genuine range: maybe from a lossy source.
    Suspicious {
        cutoff_hz: f32,
    },
    /// A brick wall well inside the audio band: made from a lossy source.
    Transcoded {
        cutoff_hz: f32,
        likely_source: String,
        confidence: f32,
    },
}

/// What the file checks found in one file, with the size and modification
/// time it had then (a changed file is checked again).
#[derive(Clone, Debug, PartialEq)]
pub struct FileResult {
    pub size: u64,
    pub mtime: u64,
    pub problem: Option<FileProblem>,
    pub spectrum: SpectrumResult,
    pub md5_mismatch: bool,
    /// The track's dynamic range (unrounded), when it has one.
    pub dr: Option<f64>,
}

/// File results by [`path_key`].
pub type Results = HashMap<String, FileResult>;

/// The key of a file in [`Results`]: its path, lower case.
pub fn path_key(path: &str) -> String {
    path.to_lowercase()
}

/// Size and modification time (Unix seconds) of a file.
pub fn file_stamp(path: &Path) -> Option<(u64, u64)> {
    let m = std::fs::metadata(path).ok()?;
    let mtime = m
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some((m.len(), mtime))
}

/// One row of the window.
#[derive(Clone, Debug, PartialEq)]
pub enum FindingKind {
    /// Copies of one song; `keeper` (a track index) is the one to keep (best
    /// quality, most tags).
    Duplicate {
        keeper: usize,
    },
    /// A tag issue of an album, or of tracks without one.
    Tags(IssueKind),
    Broken(FileProblem),
    Transcoded(SpectrumResult),
    ChecksumMismatch,
    /// An album's dynamic range (the meter's "official" value) over `tracks`
    /// tracks with a value.
    AlbumDr {
        dr: i32,
        precise: f64,
        tracks: usize,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub category: Category,
    pub kind: FindingKind,
    /// The album it is about: index into [`QuickReport::albums`].
    pub album: Option<usize>,
    /// The tracks it is about (indices into the scanned tracks).
    pub tracks: Vec<usize>,
}

/// The quick checks' result.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuickReport {
    pub albums: Vec<AlbumGroup>,
    pub findings: Vec<Finding>,
}

/// Duplicates and album tag issues of `tracks`. `has_cover(folder, album)`
/// says whether a folder has a cover image for an album (tracks with embedded
/// art count anyway).
pub fn quick_checks(
    tracks: &[TrackInfo],
    has_cover: &mut dyn FnMut(&str, &str) -> bool,
) -> QuickReport {
    let mut covers: HashMap<(String, String), bool> = HashMap::new();
    let records: Vec<TrackRecord<'_>> = tracks
        .iter()
        .map(|t| {
            let mut r = TrackRecord::from_track(t);
            if !r.has_cover && !t.album.trim().is_empty() {
                let folder = r.folder();
                let key = (folder.to_lowercase(), t.album.to_lowercase());
                r.has_cover = *covers
                    .entry(key)
                    .or_insert_with(|| has_cover(folder, &t.album));
            }
            r
        })
        .collect();
    let mut findings: Vec<Finding> =
        duplicates::find_duplicates(&records, DuplicateOptions::default())
            .into_iter()
            .map(|g| Finding {
                category: Category::Duplicates,
                kind: FindingKind::Duplicate { keeper: g.keeper },
                album: None,
                tracks: g.members,
            })
            .collect();
    let report = consistency::check_consistency(&records, &ConsistencyOptions::default());
    // Missing tags come one track at a time: one row per album and fields.
    let mut missing: HashMap<(Option<usize>, Vec<consistency::TagField>), usize> = HashMap::new();
    for issue in report.issues {
        if let IssueKind::MissingTags { fields } = &issue.kind {
            let key = (issue.album, fields.clone());
            if let Some(&at) = missing.get(&key) {
                findings[at].tracks.extend(issue.tracks);
                continue;
            }
            missing.insert(key, findings.len());
        }
        let category = match &issue.kind {
            IssueKind::MissingTags { .. } => Category::MissingTags,
            IssueKind::TrackNumberGaps { .. } => Category::Gaps,
            IssueKind::MissingCover => Category::Covers,
            _ => Category::AlbumTags,
        };
        findings.push(Finding {
            category,
            kind: FindingKind::Tags(issue.kind),
            album: issue.album,
            tracks: issue.tracks,
        });
    }
    // Each category by name: album artist and album, or artist and title.
    let key = |f: &Finding| -> (Category, String, String) {
        let album = f.album.and_then(|a| report.albums.get(a));
        match (album, &f.kind) {
            (Some(a), _) if f.tracks.len() > 1 || matches!(f.kind, FindingKind::Tags(_)) => {
                (f.category, a.artist.to_lowercase(), a.album.to_lowercase())
            }
            (_, FindingKind::Duplicate { keeper }) => {
                let t = tracks.get(*keeper);
                (
                    f.category,
                    t.map_or(String::new(), |t| t.artist.to_lowercase()),
                    t.map_or(String::new(), |t| t.title.to_lowercase()),
                )
            }
            _ => {
                let t = f.tracks.first().and_then(|&i| tracks.get(i));
                (
                    f.category,
                    t.map_or(String::new(), |t| t.artist.to_lowercase()),
                    t.map_or(String::new(), |t| t.title.to_lowercase()),
                )
            }
        }
    };
    findings.sort_by_cached_key(key);
    QuickReport {
        albums: report.albums,
        findings,
    }
}

/// The file checks' findings: broken, transcoded and damaged files (one row
/// per file, for all its tracks) and the dynamic range of every album with
/// values, lowest first.
pub fn file_findings(
    tracks: &[TrackInfo],
    albums: &[AlbumGroup],
    results: &Results,
) -> Vec<Finding> {
    let mut by_path: Vec<(String, Vec<usize>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for (i, t) in tracks.iter().enumerate() {
        let key = path_key(&t.path);
        match index.get(&key) {
            Some(&k) => by_path[k].1.push(i),
            None => {
                index.insert(key.clone(), by_path.len());
                by_path.push((key, vec![i]));
            }
        }
    }
    let mut out = Vec::new();
    for (key, idx) in &by_path {
        let Some(r) = results.get(key) else {
            continue;
        };
        if let Some(p) = &r.problem {
            out.push(Finding {
                category: Category::Broken,
                kind: FindingKind::Broken(p.clone()),
                album: None,
                tracks: idx.clone(),
            });
        }
        if matches!(
            r.spectrum,
            SpectrumResult::Transcoded { .. } | SpectrumResult::Suspicious { .. }
        ) {
            out.push(Finding {
                category: Category::Transcoded,
                kind: FindingKind::Transcoded(r.spectrum.clone()),
                album: None,
                tracks: idx.clone(),
            });
        }
        if r.md5_mismatch {
            out.push(Finding {
                category: Category::Checksum,
                kind: FindingKind::ChecksumMismatch,
                album: None,
                tracks: idx.clone(),
            });
        }
    }
    // Transcoded files: surest first.
    out.sort_by(|a, b| {
        let conf = |f: &Finding| match &f.kind {
            FindingKind::Transcoded(SpectrumResult::Transcoded { confidence, .. }) => *confidence,
            _ => 0.0,
        };
        (a.category, conf(b))
            .partial_cmp(&(b.category, conf(a)))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut drs: Vec<Finding> = albums
        .iter()
        .enumerate()
        .filter_map(|(ai, a)| {
            let mut seen = HashSet::new();
            let values: Vec<f64> = a
                .tracks
                .iter()
                .filter_map(|&i| tracks.get(i))
                .filter(|t| seen.insert(path_key(&t.path)))
                .filter_map(|t| results.get(&path_key(&t.path))?.dr)
                .collect();
            let d = crate::health::dr::album_dr(&values)?;
            Some(Finding {
                category: Category::DynamicRange,
                kind: FindingKind::AlbumDr {
                    dr: d.dr,
                    precise: d.precise,
                    tracks: d.tracks,
                },
                album: Some(ai),
                tracks: a.tracks.clone(),
            })
        })
        .collect();
    drs.sort_by(|a, b| {
        let p = |f: &Finding| match f.kind {
            FindingKind::AlbumDr { precise, .. } => precise,
            _ => 0.0,
        };
        p(a).partial_cmp(&p(b)).unwrap_or(std::cmp::Ordering::Equal)
    });
    out.extend(drs);
    out
}

/// Every finding: the quick ones, then the file checks'.
pub fn findings(tracks: &[TrackInfo], quick: &QuickReport, results: &Results) -> Vec<Finding> {
    let mut all = quick.findings.clone();
    all.extend(file_findings(tracks, &quick.albums, results));
    all
}

/// The files of `tracks` the file checks have not seen as they are now: each
/// path once, in track order (CUE tracks share their file). Streams are left out.
pub fn unchecked(tracks: &[TrackInfo], results: &Results) -> Vec<String> {
    let mut seen = HashSet::new();
    tracks
        .iter()
        .filter(|t| !t.is_stream())
        .filter(|t| seen.insert(path_key(&t.path)))
        .filter(|t| !results.contains_key(&path_key(&t.path)))
        .map(|t| t.path.clone())
        .collect()
}

/// Checks one file: decode test, transcode detection, checksum and dynamic
/// range in one decode. `None` when cancelled.
pub fn check_file(path: &str, cancel: &AtomicBool) -> Option<FileResult> {
    let (size, mtime) = file_stamp(Path::new(path)).unwrap_or((0, 0));
    let result = match analyze(Path::new(path), Checks::ALL, cancel, &mut |_| {}) {
        Err(HealthError::Cancelled) => return None,
        Err(e) => FileResult {
            size,
            mtime,
            problem: Some(FileProblem::Unreadable(e.to_string())),
            spectrum: SpectrumResult::NotChecked,
            md5_mismatch: false,
            dr: None,
        },
        Ok(report) => {
            let rate = report.format.rate;
            let problem = report.decode.as_ref().and_then(|d| {
                let first = d.first_issue.as_ref()?;
                let kind = match &first.kind {
                    DecodeIssueKind::CorruptPacket { .. } => Damage::Corrupt,
                    DecodeIssueKind::MissingFrames { .. } => Damage::MissingAudio,
                    DecodeIssueKind::ReadError { .. } => Damage::Stopped,
                    DecodeIssueKind::Truncated { .. } => Damage::Truncated,
                };
                Some(FileProblem::Damaged {
                    kind,
                    at_ms: first.ms(rate),
                    count: d.issue_count,
                })
            });
            let spectrum = match report.spectrum.as_ref().map(|s| &s.verdict) {
                Some(Verdict::Genuine) => SpectrumResult::Genuine,
                Some(Verdict::Suspicious { cutoff_hz, .. }) => SpectrumResult::Suspicious {
                    cutoff_hz: *cutoff_hz,
                },
                Some(Verdict::Transcoded {
                    cutoff_hz,
                    likely_source,
                    confidence,
                }) => SpectrumResult::Transcoded {
                    cutoff_hz: *cutoff_hz,
                    likely_source: (*likely_source).to_string(),
                    confidence: *confidence,
                },
                _ => SpectrumResult::NotChecked,
            };
            FileResult {
                size,
                mtime,
                problem,
                spectrum,
                md5_mismatch: matches!(report.flac_md5, Some(Md5Check::Mismatch { .. })),
                dr: report.dynamic_range.and_then(|d| d.dr_precise),
            }
        }
    };
    Some(result)
}

fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// `results` as the cache file's text (paths in their original spelling are
/// not needed: keys are lower case paths).
pub fn cache_text(results: &Results) -> String {
    let mut keys: Vec<&String> = results.keys().collect();
    keys.sort();
    let mut out = String::from(CACHE_HEADER);
    out.push('\n');
    for k in keys {
        let r = &results[k];
        let problem = match &r.problem {
            None => String::new(),
            Some(FileProblem::Unreadable(why)) => format!("U:{}", clean(why)),
            Some(FileProblem::Damaged { kind, at_ms, count }) => {
                format!("D:{}:{at_ms}:{count}", kind.key())
            }
        };
        let spectrum = match &r.spectrum {
            SpectrumResult::NotChecked => String::new(),
            SpectrumResult::Genuine => "G".into(),
            SpectrumResult::Suspicious { cutoff_hz } => format!("S:{cutoff_hz}"),
            SpectrumResult::Transcoded {
                cutoff_hz,
                likely_source,
                confidence,
            } => format!("T:{cutoff_hz}:{confidence}:{}", clean(likely_source)),
        };
        let dr = r.dr.map(|d| format!("{d:.4}")).unwrap_or_default();
        out.push_str(&format!(
            "{}\t{}\t{}\t{problem}\t{spectrum}\t{}\t{dr}\n",
            clean(k),
            r.size,
            r.mtime,
            if r.md5_mismatch { "M" } else { "" }
        ));
    }
    out
}

/// The results in a cache file's text; unreadable lines are skipped.
pub fn parse_cache(text: &str) -> Results {
    let mut out = Results::new();
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some(CACHE_HEADER) {
        return out;
    }
    for line in lines {
        let f: Vec<&str> = line.split('\t').collect();
        let [key, size, mtime, problem, spectrum, md5, dr] = f.as_slice() else {
            continue;
        };
        let (Ok(size), Ok(mtime)) = (size.parse::<u64>(), mtime.parse::<u64>()) else {
            continue;
        };
        let problem = if let Some(why) = problem.strip_prefix("U:") {
            Some(FileProblem::Unreadable(why.to_string()))
        } else if let Some(rest) = problem.strip_prefix("D:") {
            let p: Vec<&str> = rest.split(':').collect();
            match p.as_slice() {
                [kind, at, count] => match (Damage::parse(kind), at.parse(), count.parse()) {
                    (Some(kind), Ok(at_ms), Ok(count)) => {
                        Some(FileProblem::Damaged { kind, at_ms, count })
                    }
                    _ => continue,
                },
                _ => continue,
            }
        } else if problem.is_empty() {
            None
        } else {
            continue;
        };
        let spectrum = if spectrum.is_empty() {
            SpectrumResult::NotChecked
        } else if *spectrum == "G" {
            SpectrumResult::Genuine
        } else if let Some(c) = spectrum.strip_prefix("S:") {
            match c.parse() {
                Ok(cutoff_hz) => SpectrumResult::Suspicious { cutoff_hz },
                Err(_) => continue,
            }
        } else if let Some(rest) = spectrum.strip_prefix("T:") {
            let mut p = rest.splitn(3, ':');
            match (
                p.next().and_then(|v| v.parse().ok()),
                p.next().and_then(|v| v.parse().ok()),
                p.next(),
            ) {
                (Some(cutoff_hz), Some(confidence), Some(src)) => SpectrumResult::Transcoded {
                    cutoff_hz,
                    likely_source: src.to_string(),
                    confidence,
                },
                _ => continue,
            }
        } else {
            continue;
        };
        let dr = if dr.is_empty() {
            None
        } else {
            match dr.parse::<f64>() {
                Ok(v) if v.is_finite() => Some(v),
                _ => continue,
            }
        };
        out.insert(
            key.to_string(),
            FileResult {
                size,
                mtime,
                problem,
                spectrum,
                md5_mismatch: *md5 == "M",
                dr,
            },
        );
    }
    out
}

/// The cached results whose files still have the same size and modification
/// time (others are checked again).
pub fn load_cache(path: &Path, stamp: &mut dyn FnMut(&str) -> Option<(u64, u64)>) -> Results {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Results::new();
    };
    parse_cache(&text)
        .into_iter()
        .filter(|(k, r)| stamp(k) == Some((r.size, r.mtime)))
        .collect()
}

/// Writes the cache through a temporary file (a crash leaves the old one).
pub fn save_cache(path: &Path, results: &Results) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tsv.tmp");
    std::fs::write(&tmp, cache_text(results))?;
    std::fs::rename(&tmp, path)
}

/// What the quick scan sends back.
pub struct Scanned {
    pub quick: QuickReport,
    /// Cached file results still valid.
    pub results: Results,
}

/// The quick checks on a thread (they stat every file for the cache).
pub struct HealthScan {
    rx: Receiver<Scanned>,
    thread: Option<JoinHandle<()>>,
}

impl HealthScan {
    pub fn start(
        tracks: Arc<Vec<TrackInfo>>,
        cache: Option<PathBuf>,
        poster: Option<Poster>,
    ) -> HealthScan {
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("health-scan".into())
            .spawn(move || {
                let mut has_cover = |folder: &str, album: &str| {
                    crate::art::local::folder_image(Path::new(folder), album, true).is_some()
                };
                let quick = quick_checks(&tracks, &mut has_cover);
                let results = match &cache {
                    Some(p) => load_cache(p, &mut |k| file_stamp(Path::new(k))),
                    None => Results::new(),
                };
                let _ = tx.send(Scanned { quick, results });
                if let Some(p) = poster {
                    p.post(APP_HEALTH, 0, 0);
                }
            })
            .ok();
        HealthScan { rx, thread }
    }

    /// The result, once it is there.
    pub fn take(&mut self) -> Option<Scanned> {
        let r = self.rx.try_recv().ok()?;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        Some(r)
    }
}

/// Progress and results of a file check.
#[derive(Debug)]
pub enum CheckEvent {
    /// `done` of `total` files checked.
    Progress {
        done: usize,
        total: usize,
    },
    File {
        key: String,
        result: FileResult,
    },
    /// Finished or stopped; the cache is written.
    Done {
        stopped: bool,
    },
}

/// File checks on worker threads.
pub struct FileCheck {
    events: Arc<Mutex<Vec<CheckEvent>>>,
    posted: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FileCheck {
    /// Checks `paths` with `threads` workers (0: the processor count less one,
    /// 1–8); writes `known` plus the new results to `cache` at the end.
    pub fn start(
        paths: Vec<String>,
        known: Results,
        cache: Option<PathBuf>,
        threads: usize,
        poster: Option<Poster>,
    ) -> FileCheck {
        let events = Arc::new(Mutex::new(Vec::new()));
        let posted = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let (e, p, c) = (events.clone(), posted.clone(), cancel.clone());
        let thread = std::thread::Builder::new()
            .name("health-check".into())
            .spawn(move || {
                let push = |ev: CheckEvent| {
                    if let Ok(mut q) = e.lock() {
                        q.push(ev);
                    }
                    if !p.swap(true, Ordering::AcqRel) {
                        if let Some(poster) = poster {
                            poster.post(APP_HEALTH, 0, 0);
                        }
                    }
                };
                let total = paths.len();
                let workers = if threads == 0 {
                    std::thread::available_parallelism()
                        .map_or(2, |n| n.get())
                        .saturating_sub(1)
                        .clamp(1, 8)
                } else {
                    threads
                }
                .min(total.max(1));
                let next = AtomicUsize::new(0);
                let done = AtomicUsize::new(0);
                let found: Mutex<Results> = Mutex::new(Results::new());
                let last = Mutex::new(Instant::now());
                std::thread::scope(|s| {
                    for _ in 0..workers {
                        s.spawn(|| loop {
                            if c.load(Ordering::Relaxed) {
                                break;
                            }
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            let Some(path) = paths.get(i) else {
                                break;
                            };
                            let Some(result) = check_file(path, &c) else {
                                break;
                            };
                            let key = path_key(path);
                            if let Ok(mut f) = found.lock() {
                                f.insert(key.clone(), result.clone());
                            }
                            push(CheckEvent::File { key, result });
                            let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                            let due = last.lock().is_ok_and(|mut l| {
                                let due = l.elapsed() >= PROGRESS_EVERY || n == total;
                                if due {
                                    *l = Instant::now();
                                }
                                due
                            });
                            if due {
                                push(CheckEvent::Progress { done: n, total });
                            }
                        });
                    }
                });
                let stopped = c.load(Ordering::Relaxed);
                if let Some(path) = &cache {
                    let mut all = known;
                    if let Ok(f) = found.into_inner() {
                        all.extend(f);
                    }
                    if let Err(err) = save_cache(path, &all) {
                        crate::log_error!("health cache: {err}");
                    }
                }
                push(CheckEvent::Done { stopped });
            })
            .ok();
        FileCheck {
            events,
            posted,
            cancel,
            thread,
        }
    }

    pub fn take(&self) -> Vec<CheckEvent> {
        self.posted.store(false, Ordering::Release);
        self.events
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    }

    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn stopping(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

impl Drop for FileCheck {
    fn drop(&mut self) {
        self.stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(path: &str, title: &str, album: &str, no: u32) -> TrackInfo {
        TrackInfo {
            path: path.into(),
            title: title.into(),
            artist: "Northern Static".into(),
            album: album.into(),
            date: "2019".into(),
            genre: "Indie Rock".into(),
            track_no: no,
            duration_ms: 200_000 + u64::from(no) * 1000,
            has_art: true,
            ..TrackInfo::default()
        }
    }

    #[test]
    fn quick_checks_sort_issues_into_categories() {
        let mut tracks = vec![
            track(r"C:\M\A\01.flac", "Harbour Lights", "Low Tide Radio", 1),
            track(r"C:\M\A\02.flac", "Static Bloom", "Low Tide Radio", 2),
            track(r"C:\M\A\04.flac", "Paper Boats", "Low Tide Radio", 4),
            // A copy of the first track elsewhere.
            track(r"C:\M\Copies\01.mp3", "Harbour Lights", "Low Tide Radio", 1),
        ];
        tracks[3].lossless = false;
        tracks[1].genre.clear();
        let mut covers = 0;
        let q = quick_checks(&tracks, &mut |_, _| {
            covers += 1;
            false
        });
        assert_eq!(covers, 0, "every track has embedded art");
        let cats: Vec<Category> = q.findings.iter().map(|f| f.category).collect();
        assert!(cats.contains(&Category::Duplicates), "{cats:?}");
        assert!(cats.contains(&Category::MissingTags), "{cats:?}");
        assert!(cats.contains(&Category::Gaps), "{cats:?}");
        let dup = q
            .findings
            .iter()
            .find(|f| f.category == Category::Duplicates)
            .expect("duplicate");
        assert_eq!(dup.tracks.len(), 2);
        // Without embedded art the folder decides, once per folder and album.
        for t in &mut tracks {
            t.has_art = false;
        }
        let mut asked = Vec::new();
        let q = quick_checks(&tracks, &mut |folder, _| {
            asked.push(folder.to_string());
            folder.ends_with('A')
        });
        assert_eq!(asked, [r"C:\M\A", r"C:\M\Copies"]);
        assert!(q.findings.iter().any(|f| f.category == Category::Covers));
    }

    #[test]
    fn file_findings_and_album_dr() {
        let tracks = vec![
            track(r"C:\M\A\01.flac", "One", "Low Tide Radio", 1),
            track(r"C:\M\A\02.flac", "Two", "Low Tide Radio", 2),
            track(r"C:\M\B\01.flac", "Three", "Paper Satellites", 1),
        ];
        let q = quick_checks(&tracks, &mut |_, _| true);
        let mut results = Results::new();
        let ok = |dr: f64| FileResult {
            size: 1,
            mtime: 2,
            problem: None,
            spectrum: SpectrumResult::Genuine,
            md5_mismatch: false,
            dr: Some(dr),
        };
        results.insert(path_key(r"C:\M\A\01.flac"), ok(7.6));
        results.insert(
            path_key(r"C:\M\A\02.flac"),
            FileResult {
                spectrum: SpectrumResult::Transcoded {
                    cutoff_hz: 16_000.0,
                    likely_source: "MP3 ≤ 128 kbps".into(),
                    confidence: 0.9,
                },
                md5_mismatch: true,
                ..ok(8.2)
            },
        );
        results.insert(
            path_key(r"C:\M\B\01.flac"),
            FileResult {
                problem: Some(FileProblem::Damaged {
                    kind: Damage::Corrupt,
                    at_ms: 61_000,
                    count: 3,
                }),
                ..ok(12.4)
            },
        );
        let f = file_findings(&tracks, &q.albums, &results);
        let cats: Vec<Category> = f.iter().map(|x| x.category).collect();
        assert_eq!(
            cats,
            [
                Category::Broken,
                Category::Transcoded,
                Category::Checksum,
                Category::DynamicRange,
                Category::DynamicRange
            ]
        );
        // Albums by dynamic range, lowest first: (8 + 8) / 2 = 8, then 12.
        let drs: Vec<i32> = f
            .iter()
            .filter_map(|x| match x.kind {
                FindingKind::AlbumDr { dr, .. } => Some(dr),
                _ => None,
            })
            .collect();
        assert_eq!(drs, [8, 12]);
        assert_eq!(unchecked(&tracks, &results), Vec::<String>::new());
        let mut fewer = results.clone();
        fewer.remove(&path_key(r"C:\M\B\01.flac"));
        assert_eq!(unchecked(&tracks, &fewer), [r"C:\M\B\01.flac"]);
    }

    #[test]
    fn the_cache_round_trips_and_drops_changed_files() {
        let mut results = Results::new();
        results.insert(
            r"c:\m\a.flac".into(),
            FileResult {
                size: 10,
                mtime: 20,
                problem: Some(FileProblem::Unreadable("unsupported\tformat".into())),
                spectrum: SpectrumResult::NotChecked,
                md5_mismatch: false,
                dr: None,
            },
        );
        results.insert(
            r"c:\m\b.flac".into(),
            FileResult {
                size: 11,
                mtime: 21,
                problem: Some(FileProblem::Damaged {
                    kind: Damage::Truncated,
                    at_ms: 5,
                    count: 1,
                }),
                spectrum: SpectrumResult::Transcoded {
                    cutoff_hz: 16_000.0,
                    likely_source: "MP3 ≤ 128 kbps: low".into(),
                    confidence: 0.75,
                },
                md5_mismatch: true,
                dr: Some(9.25),
            },
        );
        results.insert(
            r"c:\m\c.flac".into(),
            FileResult {
                size: 12,
                mtime: 22,
                problem: None,
                spectrum: SpectrumResult::Suspicious {
                    cutoff_hz: 19_500.5,
                },
                md5_mismatch: false,
                dr: Some(11.0),
            },
        );
        let text = cache_text(&results);
        let mut back = parse_cache(&text);
        // The tab in the reason became a space.
        if let Some(r) = results.get_mut(r"c:\m\a.flac") {
            r.problem = Some(FileProblem::Unreadable("unsupported format".into()));
        }
        assert_eq!(back, results);
        // Broken lines are skipped, a foreign file is ignored.
        let broken = format!("{text}x\t1\n{}\tz\t2\t\t\t\t\n", r"c:\m\d.flac");
        assert_eq!(parse_cache(&broken).len(), 3);
        assert!(parse_cache("path\t1\t2\t\t\t\t\n").is_empty());
        // Loading keeps only files whose size and time still match.
        let dir = std::env::temp_dir().join(format!("lorem-health-cache-{}", std::process::id()));
        let path = dir.join("health.tsv");
        save_cache(&path, &results).expect("save");
        let loaded = load_cache(&path, &mut |k| match k {
            r"c:\m\a.flac" => Some((10, 20)),
            r"c:\m\b.flac" => Some((11, 999)),
            _ => None,
        });
        back.retain(|k, _| k == r"c:\m\a.flac");
        assert_eq!(loaded, back);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

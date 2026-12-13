//! CUE sheets as tracks (README §9 "CUE sheet", FLAC "Gömülü CUESHEET").
//!
//! An external `.cue` and the image files it names, or a FLAC file's embedded sheet (a
//! `CUESHEET` Vorbis comment, else a CUESHEET metadata block), become virtual tracks
//! `path#N`: `path` is the image, `N` the track number, and every track plays from its
//! `INDEX 01` to the next track's `INDEX 01` in the same file, the last one to the end.
//!
//! * `FILE` names are resolved against the sheet's folder ([`resolve_file`]):
//!   case-insensitively, and when the named file does not exist, by a file with the
//!   same stem and another audio extension (a sheet written for `album.wav` next to
//!   the `album.flac` it was encoded to).
//! * Metadata: the track's TITLE (else "Track NN") and PERFORMER (else the sheet's),
//!   the sheet's TITLE as album and PERFORMER as album artist, `REM GENRE`, `REM DATE`,
//!   `REM COMMENT`, `REM DISCNUMBER` / `REM TOTALDISCS`, the track's
//!   `REM REPLAYGAIN_TRACK_*` and the sheet's `REM REPLAYGAIN_ALBUM_*`. Album-level
//!   values the sheet leaves out come from the image's own tags; stream properties
//!   come from the image, read once per image.
//! * Sheets are decoded as UTF-8 (BOM or not), UTF-16 with a BOM, else in the system's
//!   ANSI code page.
//! * Tracks of an external sheet carry the image's and the sheet's sizes added up and
//!   the later of their mtimes, so the library scanner (§10.2) notices an edit of
//!   either file.
//! * Sheets with one track per file split nothing on their own: a folder's sheet takes
//!   over its images ([`folder_claims`]) and an embedded sheet splits its file only
//!   when some file of the sheet holds two or more tracks, so per-track rips that come
//!   with a sheet stay plain files. A `.cue` added explicitly always expands.

use super::read;
use crate::library::track::TrackInfo;
use crate::playlist::cue::{self as sheet, CueFile, CueSheet, CueTrack, TrackRange};
use crate::t;
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Larger files are not read as sheets.
const MAX_SHEET: u64 = 1 << 20;
/// Larger FLAC metadata blocks are skipped.
const MAX_BLOCK: usize = 1 << 24;
/// FLAC metadata block types.
const STREAMINFO: u8 = 0;
const VORBIS_COMMENT: u8 = 4;
const CUESHEET: u8 = 5;

/// Whether `path` names a `.cue` file.
pub fn is_cue(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cue"))
}

/// Reads and parses a `.cue` file (UTF-8 with or without BOM, UTF-16 with BOM, else
/// the system ANSI code page).
pub fn read_sheet(path: &Path) -> Result<CueSheet, String> {
    let meta = std::fs::metadata(path).map_err(|e| io_reason(&e))?;
    if meta.is_dir() {
        return Err(t!("player.is_folder").into());
    }
    if meta.len() > MAX_SHEET {
        return Err(t!("playlist_io.cue_too_large").into());
    }
    let bytes = std::fs::read(path).map_err(|e| io_reason(&e))?;
    let text = sheet::decode_bytes_with(&bytes, crate::sys::text::ansi_to_string);
    sheet::parse(&text).map_err(|e| e.to_string())
}

/// The existing file a `FILE` entry names: `name` (absolute, or relative to `dir`) when
/// it exists, else the file of that folder whose name matches case-insensitively, else
/// one with the same stem and another audio extension.
pub fn resolve_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let candidate = dir.join(name);
    if candidate.is_file() {
        return Some(candidate);
    }
    let folder = candidate.parent()?;
    let wanted = candidate.file_name()?.to_string_lossy().into_owned();
    let files: Vec<PathBuf> = std::fs::read_dir(folder)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    pick(&wanted, &files).cloned()
}

/// Every track of an external sheet, in sheet order. `FILE` entries whose image is
/// missing or unreadable are skipped; fails when the sheet cannot be read or no image
/// gives a track (the reason names the first missing image).
pub fn expand_cue(cue: &Path) -> Result<Vec<TrackInfo>, String> {
    let s = read_sheet(cue)?;
    let (tracks, error) = build(&s, cue, None);
    if tracks.is_empty() {
        return Err(error.unwrap_or_else(|| t!("playlist_io.cue_no_audio").into()));
    }
    Ok(tracks)
}

/// The tracks `cue` defines for `image` (the `FILE` entries that resolve to it).
pub fn tracks_for_image(cue: &Path, image: &Path) -> Result<Vec<TrackInfo>, String> {
    let s = read_sheet(cue)?;
    let info = read::read(image)?;
    let (tracks, _) = build(&s, cue, Some((image, &info)));
    if tracks.is_empty() {
        return Err(t!("playlist_io.cue_no_tracks_for_file").into());
    }
    Ok(tracks)
}

/// An audio file as tracks: its embedded sheet's tracks when that splits the file,
/// else the file itself.
pub fn read_file(path: &Path) -> Result<Vec<TrackInfo>, String> {
    let info = read::read(path)?;
    Ok(match embedded_tracks(path, &info) {
        Some(tracks) => tracks,
        None => vec![info],
    })
}

/// Any file as tracks: a `.cue` expands ([`expand_cue`]), anything else is read with
/// [`read_file`].
pub fn read_tracks(path: &Path) -> Result<Vec<TrackInfo>, String> {
    if is_cue(path) {
        expand_cue(path)
    } else {
        read_file(path)
    }
}

/// Everything `path` can be shown as now, for refreshing playlist items that name only
/// a file (restored playlists): the file itself plus the tracks of the sheets next to
/// it that describe it (the first sheet by name wins a track number), or else those of
/// its embedded sheet. A `.cue` gives its tracks; unreadable files give nothing.
pub fn refresh(path: &Path) -> Vec<TrackInfo> {
    if is_cue(path) {
        return expand_cue(path).unwrap_or_default();
    }
    let Ok(info) = read::read(path) else {
        return Vec::new();
    };
    let mut out = vec![info.clone()];
    let mut seen = HashSet::new();
    for cue in sheets_for_image(path) {
        let Ok(s) = read_sheet(&cue) else {
            continue;
        };
        let (tracks, _) = build(&s, &cue, Some((path, &info)));
        out.extend(tracks.into_iter().filter(|t| seen.insert(t.subsong)));
    }
    if seen.is_empty() {
        out.extend(embedded_tracks(path, &info).unwrap_or_default());
    }
    out
}

/// The virtual track `path#subsong`, from a sheet next to the file or its embedded
/// sheet ([`refresh`]).
pub fn find_track(path: &Path, subsong: u32) -> Option<TrackInfo> {
    if subsong == 0 {
        return None;
    }
    refresh(path).into_iter().find(|t| t.subsong == subsong)
}

/// The sheets in `image`'s folder with a `FILE` entry naming it, by name.
pub fn sheets_for_image(image: &Path) -> Vec<PathBuf> {
    let Some(dir) = image.parent() else {
        return Vec::new();
    };
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut sheets = Vec::new();
    let mut audio = Vec::new();
    for p in rd.filter_map(|e| e.ok()).map(|e| e.path()) {
        if !p.is_file() {
            continue;
        }
        if is_cue(&p) {
            sheets.push(p);
        } else if read::is_audio(&p) {
            audio.push(p);
        }
    }
    sort_by_name(&mut sheets);
    sort_by_name(&mut audio);
    sheets
        .into_iter()
        .filter(|cue| {
            read_sheet(cue).is_ok_and(|s| {
                local_images(&s, cue, &audio)
                    .iter()
                    .any(|img| same_path(img, image))
            })
        })
        .collect()
}

/// A sheet a folder uses and the images it takes over there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub sheet: PathBuf,
    pub images: Vec<PathBuf>,
}

/// Which of a folder's sheets stand for which of its audio files (README §9: an image a
/// sheet describes is not listed on its own). Sheets go in name order and every image
/// goes to the first sheet naming it; a sheet counts when it takes at least one image
/// and some `FILE` entry of it holds two or more tracks. Unreadable sheets and sheets
/// naming no free image of `audio` are left out. Only `FILE` entries naming a file of
/// the sheet's own folder are considered.
pub fn folder_claims(sheets: &[PathBuf], audio: &[PathBuf]) -> Vec<Claim> {
    let mut order: Vec<&PathBuf> = sheets.iter().collect();
    order.sort_by_key(|p| p.to_string_lossy().to_lowercase());
    let mut taken: Vec<PathBuf> = Vec::new();
    let mut out = Vec::new();
    for cue in order {
        let Ok(s) = read_sheet(cue) else {
            continue;
        };
        if !splits(&s) {
            continue;
        }
        let images: Vec<PathBuf> = local_images(&s, cue, audio)
            .into_iter()
            .filter(|img| !taken.iter().any(|t| same_path(t, img)))
            .collect();
        if images.is_empty() {
            continue;
        }
        taken.extend(images.iter().cloned());
        out.push(Claim {
            sheet: cue.clone(),
            images,
        });
    }
    out
}

/// Removes from `files` the images that the sheets among `explicit` describe (a sheet
/// added together with its image lists the image once, as tracks).
pub fn hide_described(files: &mut Vec<PathBuf>, explicit: &[PathBuf]) {
    let mut described: Vec<PathBuf> = Vec::new();
    for cue in explicit.iter().filter(|p| is_cue(p)) {
        let Ok(s) = read_sheet(cue) else {
            continue;
        };
        let dir = cue.parent().unwrap_or_else(|| Path::new(""));
        described.extend(
            s.files
                .iter()
                .filter(|f| has_tracks(f))
                .filter_map(|f| resolve_file(dir, &f.path)),
        );
    }
    if !described.is_empty() {
        files.retain(|p| is_cue(p) || !described.iter().any(|d| same_path(d, p)));
    }
}

/// The tracks of a FLAC file's embedded cue sheet (`image`: the file as read): the
/// `CUESHEET` Vorbis comment, else the CUESHEET metadata block, with titles and
/// performers from `CUE_TRACKnn_TITLE` / `CUE_TRACKnn_PERFORMER` comments when given.
/// `None` without a sheet or when it does not split the file (fewer than two tracks).
pub fn embedded_tracks(path: &Path, image: &TrackInfo) -> Option<Vec<TrackInfo>> {
    let flac = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("flac"));
    if !flac {
        return None;
    }
    let meta = flac_meta(path).ok()?;
    let mut tracks = from_comment(&meta, image).or_else(|| from_block(&meta, image))?;
    if tracks.len() < 2 {
        return None;
    }
    apply_overrides(&mut tracks, &meta.comments);
    Some(tracks)
}

// ---- building tracks ------------------------------------------------------------

/// The tracks of sheet `s` (read from `cue`): every `FILE` entry's, or with `only` just
/// those of the entries resolving to that image (already read). Returns the first
/// problem met (missing or unreadable image) too.
fn build(
    s: &CueSheet,
    cue: &Path,
    only: Option<(&Path, &TrackInfo)>,
) -> (Vec<TrackInfo>, Option<String>) {
    let dir = cue.parent().unwrap_or_else(|| Path::new(""));
    let total = track_total(s);
    let (size, mtime) = signature(cue);
    let mut seen = HashSet::new();
    let mut images: Vec<(PathBuf, TrackInfo)> = Vec::new();
    let mut out = Vec::new();
    let mut error = None;
    for file in s.files.iter().filter(|f| has_tracks(f)) {
        let resolved = resolve_file(dir, &file.path);
        let info = match (resolved, only) {
            (Some(p), Some((image, info))) => same_path(&p, image).then(|| info.clone()),
            (Some(p), None) => match images.iter().find(|(q, _)| same_path(q, &p)) {
                Some((_, info)) => Some(info.clone()),
                None => match read::read(&p) {
                    Ok(info) => {
                        images.push((p, info.clone()));
                        Some(info)
                    }
                    Err(e) => {
                        error.get_or_insert_with(|| format!("{}: {e}", file.path));
                        None
                    }
                },
            },
            (None, None) => {
                error.get_or_insert_with(|| t!("playlist_io.cue_image_missing", file = file.path));
                None
            }
            (None, Some(_)) => None,
        };
        match info {
            Some(info) => out.extend(file_tracks(s, file, &info, total, &mut seen)),
            None => seen.extend(file.tracks.iter().map(|t| t.number)),
        }
    }
    for t in &mut out {
        t.size = t.size.saturating_add(size);
        t.mtime = t.mtime.max(mtime);
    }
    (out, error)
}

/// The tracks of one `FILE` entry played from `image`; numbers already in `seen` (and
/// track 0) are skipped.
fn file_tracks(
    s: &CueSheet,
    file: &CueFile,
    image: &TrackInfo,
    total: u32,
    seen: &mut HashSet<u32>,
) -> Vec<TrackInfo> {
    file.tracks
        .iter()
        .zip(sheet::track_ranges(file))
        .filter(|(t, _)| t.number > 0 && seen.insert(t.number))
        .map(|(t, r)| track(s, t, r, image, total))
        .collect()
}

fn track(s: &CueSheet, t: &CueTrack, r: TrackRange, image: &TrackInfo, total: u32) -> TrackInfo {
    let (disc_no, disc_total) = disc(s, image);
    let duration_ms = match r.end_ms {
        Some(end) => end.saturating_sub(r.start_ms),
        None => image.duration_ms.saturating_sub(r.start_ms),
    };
    let or = |v: &Option<String>, fallback: &str| v.clone().unwrap_or_else(|| fallback.into());
    TrackInfo {
        path: image.path.clone(),
        subsong: t.number,
        title: t
            .title
            .clone()
            .unwrap_or_else(|| format!("Track {:02}", t.number)),
        artist: t
            .performer
            .clone()
            .unwrap_or_else(|| or(&s.performer, &image.artist)),
        album_artist: or(&s.performer, &image.album_artist),
        album: or(&s.title, &image.album),
        date: or(&s.date, &image.date),
        genre: or(&s.genre, &image.genre),
        comment: rem(&s.rem, "COMMENT").map_or_else(|| image.comment.clone(), str::to_string),
        track_no: t.number,
        track_total: total,
        disc_no,
        disc_total,
        duration_ms,
        codec: image.codec.clone(),
        bitrate: image.bitrate,
        samplerate: image.samplerate,
        channels: image.channels,
        bits: image.bits,
        lossless: image.lossless,
        size: image.size,
        mtime: image.mtime,
        rg_track_gain: gain(rem(&t.rem, "REPLAYGAIN_TRACK_GAIN")),
        rg_track_peak: peak(rem(&t.rem, "REPLAYGAIN_TRACK_PEAK")),
        rg_album_gain: gain(rem(&s.rem, "REPLAYGAIN_ALBUM_GAIN")).or(image.rg_album_gain),
        rg_album_peak: peak(rem(&s.rem, "REPLAYGAIN_ALBUM_PEAK")).or(image.rg_album_peak),
        has_art: image.has_art,
        start_ms: r.start_ms,
        end_ms: r.end_ms,
        ..TrackInfo::default()
    }
}

/// Disc number and count: `REM DISCNUMBER` (`2` or `2/3`), `REM TOTALDISCS` /
/// `REM DISCTOTAL`, else the image's.
fn disc(s: &CueSheet, image: &TrackInfo) -> (u32, u32) {
    let (no, mut total) = number_pair(rem(&s.rem, "DISCNUMBER"));
    if total == 0 {
        total = rem(&s.rem, "TOTALDISCS")
            .or_else(|| rem(&s.rem, "DISCTOTAL"))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);
    }
    (
        if no == 0 { image.disc_no } else { no },
        if total == 0 { image.disc_total } else { total },
    )
}

/// `2` or `2/3` → (2, 3); 0 = unknown.
fn number_pair(s: Option<&str>) -> (u32, u32) {
    let Some(s) = s else {
        return (0, 0);
    };
    let (a, b) = s.split_once('/').unwrap_or((s, ""));
    (a.trim().parse().unwrap_or(0), b.trim().parse().unwrap_or(0))
}

/// First non-empty value of a `REM` key.
fn rem<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, v)| k == key && !v.is_empty())
        .map(|(_, v)| v.as_str())
}

/// `-6.53 dB` → −6.53.
fn gain(s: Option<&str>) -> Option<f32> {
    let s = s?.trim();
    let number = s
        .len()
        .checked_sub(2)
        .filter(|&i| s.get(i..).is_some_and(|u| u.eq_ignore_ascii_case("db")))
        .and_then(|i| s.get(..i))
        .unwrap_or(s);
    number.trim().parse().ok()
}

fn peak(s: Option<&str>) -> Option<f32> {
    s?.trim().parse().ok()
}

/// Number of distinct track numbers (track 0 aside).
fn track_total(s: &CueSheet) -> u32 {
    let mut seen = HashSet::new();
    let n = s
        .files
        .iter()
        .flat_map(|f| &f.tracks)
        .filter(|t| t.number > 0 && seen.insert(t.number))
        .count();
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn has_tracks(file: &CueFile) -> bool {
    file.tracks.iter().any(|t| t.number > 0)
}

/// Some `FILE` entry holds two or more tracks.
fn splits(s: &CueSheet) -> bool {
    s.files
        .iter()
        .any(|f| f.tracks.iter().filter(|t| t.number > 0).count() >= 2)
}

/// Size and mtime (whole seconds) of a file; zeros when unknown.
fn signature(path: &Path) -> (u64, i64) {
    let Ok(meta) = std::fs::metadata(path) else {
        return (0, 0);
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    (meta.len(), mtime)
}

/// Why a file cannot be read, in the interface language (§18).
fn io_reason(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => t!("error.file_not_found"),
        std::io::ErrorKind::PermissionDenied => t!("player.access_denied"),
        _ => t!("player.read_error"),
    }
    .to_string()
}

// ---- file names -------------------------------------------------------------------

/// The images of `audio` (files of the sheet's folder) that the `FILE` entries of `s`
/// name, without repeats.
fn local_images(s: &CueSheet, cue: &Path, audio: &[PathBuf]) -> Vec<PathBuf> {
    let dir = cue.parent().unwrap_or_else(|| Path::new(""));
    let mut out: Vec<PathBuf> = Vec::new();
    for file in s.files.iter().filter(|f| has_tracks(f)) {
        let Some(name) = local_name(dir, &file.path) else {
            continue;
        };
        if let Some(hit) = pick(&name, audio) {
            if !out.iter().any(|o| same_path(o, hit)) {
                out.push(hit.clone());
            }
        }
    }
    out
}

/// The file name of a `FILE` entry that names a file of `dir`: a bare name, or an
/// absolute path into `dir`.
fn local_name(dir: &Path, name: &str) -> Option<String> {
    let p = Path::new(name.trim());
    let file = p.file_name()?.to_string_lossy().into_owned();
    match p.parent() {
        Some(parent) if parent.as_os_str().is_empty() => Some(file),
        Some(parent) if p.is_absolute() && same_path(parent, dir) => Some(file),
        _ => None,
    }
}

/// The candidate named `wanted` (case-insensitively), else the first audio file (not a
/// sheet) with the same stem.
fn pick<'a>(wanted: &str, candidates: &'a [PathBuf]) -> Option<&'a PathBuf> {
    let exact = candidates.iter().find(|p| {
        p.file_name()
            .is_some_and(|n| eq_nocase(&n.to_string_lossy(), wanted))
    });
    if exact.is_some() {
        return exact;
    }
    let stem = Path::new(wanted)
        .file_stem()?
        .to_string_lossy()
        .into_owned();
    candidates.iter().find(|p| {
        read::is_audio(p)
            && !is_cue(p)
            && p.file_stem()
                .is_some_and(|s| eq_nocase(&s.to_string_lossy(), &stem))
    })
}

fn eq_nocase(a: &str, b: &str) -> bool {
    a.chars()
        .flat_map(char::to_lowercase)
        .eq(b.chars().flat_map(char::to_lowercase))
}

/// Paths compared as Windows does: `/` = `\`, case-insensitive, trailing separators
/// ignored.
fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_string()
    };
    eq_nocase(&norm(a), &norm(b))
}

fn sort_by_name(paths: &mut [PathBuf]) {
    paths.sort_by_key(|p| p.to_string_lossy().to_lowercase());
}

// ---- embedded sheets ----------------------------------------------------------------

/// The FLAC metadata an embedded sheet needs.
#[derive(Default)]
struct FlacMeta {
    rate: u32,
    /// Vorbis comments, keys uppercased.
    comments: Vec<(String, String)>,
    cuesheet: Option<Vec<u8>>,
}

impl FlacMeta {
    fn comment(&self, key: &str) -> Option<&str> {
        self.comments
            .iter()
            .find(|(k, v)| k == key && !v.trim().is_empty())
            .map(|(_, v)| v.as_str())
    }
}

/// Tracks of a `CUESHEET` comment: the first `FILE` entry with tracks.
fn from_comment(meta: &FlacMeta, image: &TrackInfo) -> Option<Vec<TrackInfo>> {
    let s = sheet::parse(meta.comment("CUESHEET")?).ok()?;
    let file = s.files.iter().find(|f| has_tracks(f))?;
    let one = CueSheet {
        files: vec![file.clone()],
        ..s.clone()
    };
    let total = track_total(&one);
    Some(file_tracks(&one, file, image, total, &mut HashSet::new()))
}

/// Tracks of a CUESHEET metadata block (no names: "Track NN" unless overridden).
fn from_block(meta: &FlacMeta, image: &TrackInfo) -> Option<Vec<TrackInfo>> {
    let rate = u64::from(meta.rate);
    if rate == 0 {
        return None;
    }
    let points = cuesheet_points(meta.cuesheet.as_deref()?)?;
    let file = CueFile {
        tracks: points
            .into_iter()
            .map(|(number, sample)| CueTrack {
                number,
                start_ms: sample.saturating_mul(1000) / rate,
                ..CueTrack::default()
            })
            .collect(),
        ..CueFile::default()
    };
    let s = CueSheet {
        files: vec![file.clone()],
        ..CueSheet::default()
    };
    let total = track_total(&s);
    Some(file_tracks(&s, &file, image, total, &mut HashSet::new()))
}

/// `CUE_TRACKnn_TITLE` and `CUE_TRACKnn_PERFORMER` / `CUE_TRACKnn_ARTIST` comments.
fn apply_overrides(tracks: &mut [TrackInfo], comments: &[(String, String)]) {
    for (key, value) in comments {
        let Some((number, field)) = key
            .strip_prefix("CUE_TRACK")
            .and_then(|rest| rest.split_once('_'))
        else {
            continue;
        };
        let Ok(n) = number.parse::<u32>() else {
            continue;
        };
        let Some(t) = tracks.iter_mut().find(|t| t.subsong == n) else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match field {
            "TITLE" => t.title = value.to_string(),
            "PERFORMER" | "ARTIST" => t.artist = value.to_string(),
            _ => {}
        }
    }
}

/// (track number, sample of `INDEX 01`) of the audio tracks of a CUESHEET block body;
/// the lead-out (170 or 255) and tracks without index 1 are left out.
fn cuesheet_points(body: &[u8]) -> Option<Vec<(u32, u64)>> {
    // Catalog (128), lead-in samples (8), CD flag + reserved (259), track count (1).
    const HEAD: usize = 128 + 8 + 259;
    let be64 = |at: usize| -> Option<u64> {
        let b: [u8; 8] = body.get(at..at + 8)?.try_into().ok()?;
        Some(u64::from_be_bytes(b))
    };
    let count = *body.get(HEAD)?;
    let mut pos = HEAD + 1;
    let mut out = Vec::new();
    for _ in 0..count {
        // Offset (8), number (1), ISRC (12), type/pre-emphasis + reserved (14), indices (1).
        let offset = be64(pos)?;
        let number = *body.get(pos + 8)?;
        let audio = body.get(pos + 21)? & 0x80 == 0;
        let indices = *body.get(pos + 35)?;
        pos += 36;
        let mut start = None;
        for _ in 0..indices {
            // Offset (8), number (1), reserved (3).
            let at = be64(pos)?;
            if *body.get(pos + 8)? == 1 && start.is_none() {
                start = Some(offset.saturating_add(at));
            }
            pos += 12;
        }
        let lead_out = number == 170 || number == 255;
        if let Some(start) = start.filter(|_| audio && !lead_out && number > 0) {
            out.push((u32::from(number), start));
        }
    }
    Some(out)
}

/// Reads STREAMINFO's sample rate, the Vorbis comments and the CUESHEET block.
fn flac_meta(path: &Path) -> std::io::Result<FlacMeta> {
    let mut f = std::fs::File::open(path)?;
    let start = flac_start(&mut f)?;
    f.seek(SeekFrom::Start(start + 4))?;
    let mut meta = FlacMeta::default();
    loop {
        let mut head = [0u8; 4];
        f.read_exact(&mut head)?;
        let last = head[0] & 0x80 != 0;
        let kind = head[0] & 0x7F;
        let len = (usize::from(head[1]) << 16) | (usize::from(head[2]) << 8) | usize::from(head[3]);
        if matches!(kind, STREAMINFO | VORBIS_COMMENT | CUESHEET) && len <= MAX_BLOCK {
            let mut body = vec![0u8; len];
            f.read_exact(&mut body)?;
            match kind {
                STREAMINFO => meta.rate = streaminfo_rate(&body),
                VORBIS_COMMENT => meta.comments = vorbis_comments(&body),
                _ => meta.cuesheet = Some(body),
            }
        } else if kind == 0x7F {
            break;
        } else {
            f.seek(SeekFrom::Current(i64::try_from(len).unwrap_or(i64::MAX)))?;
        }
        if last {
            break;
        }
    }
    Ok(meta)
}

/// Offset of the `fLaC` marker (after a leading ID3v2 tag, if any).
fn flac_start(f: &mut std::fs::File) -> std::io::Result<u64> {
    let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidData, "not a FLAC file");
    let mut head = [0u8; 10];
    f.read_exact(&mut head[..4])?;
    if &head[..4] == b"fLaC" {
        return Ok(0);
    }
    if &head[..3] != b"ID3" {
        return Err(invalid());
    }
    f.read_exact(&mut head[4..])?;
    let size = head[6..10]
        .iter()
        .fold(0u64, |acc, b| (acc << 7) | u64::from(b & 0x7F));
    let footer = if head[5] & 0x10 != 0 { 10 } else { 0 };
    let start = 10 + size + footer;
    let mut marker = [0u8; 4];
    f.seek(SeekFrom::Start(start))?;
    f.read_exact(&mut marker)?;
    if &marker == b"fLaC" {
        Ok(start)
    } else {
        Err(invalid())
    }
}

/// The 20-bit sample rate of a STREAMINFO body.
fn streaminfo_rate(body: &[u8]) -> u32 {
    match body.get(10..13) {
        Some(b) => (u32::from(b[0]) << 12) | (u32::from(b[1]) << 4) | (u32::from(b[2]) >> 4),
        None => 0,
    }
}

/// `KEY=value` items of a VORBIS_COMMENT body (keys uppercased); stops at the first
/// malformed item.
fn vorbis_comments(body: &[u8]) -> Vec<(String, String)> {
    let le32 = |at: usize| -> Option<usize> {
        let b: [u8; 4] = body.get(at..at + 4)?.try_into().ok()?;
        usize::try_from(u32::from_le_bytes(b)).ok()
    };
    let mut out = Vec::new();
    let Some(vendor) = le32(0) else {
        return out;
    };
    let mut pos = 4usize.saturating_add(vendor);
    let Some(count) = le32(pos) else {
        return out;
    };
    pos += 4;
    for _ in 0..count {
        let Some(len) = le32(pos) else {
            break;
        };
        let Some(item) = body.get(pos + 4..pos.saturating_add(4).saturating_add(len)) else {
            break;
        };
        pos += 4 + len;
        let text = String::from_utf8_lossy(item);
        if let Some((k, v)) = text.split_once('=') {
            out.push((k.to_ascii_uppercase(), v.to_string()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::fixtures::{flac_add_metadata, flac_cuesheet, write_flac, write_wav, Pcm};

    struct Temp(PathBuf);

    impl Temp {
        fn new(tag: &str) -> Temp {
            let d = std::env::temp_dir().join(format!("lorem-tagcue-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).expect("dir");
            Temp(d)
        }

        fn at(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `seconds` of silence, 8 kHz mono 16-bit.
    fn wav(path: &Path, seconds: usize) {
        write_wav(path, 8000, 1, Pcm::I16, &vec![0.0; 8000 * seconds]).expect("wav");
    }

    const SHEET: &str = "REM GENRE \"Indie Rock\"\nREM DATE 2019\nREM DISCNUMBER 1/2\n\
        REM REPLAYGAIN_ALBUM_GAIN -7.50 dB\nREM REPLAYGAIN_ALBUM_PEAK 0.9\n\
        PERFORMER \"Northern Static\"\nTITLE \"Low Tide Radio\"\nFILE \"image.wav\" WAVE\n\
        TRACK 01 AUDIO\nTITLE \"Harbour Lights\"\nREM REPLAYGAIN_TRACK_GAIN -8.25 dB\n\
        REM REPLAYGAIN_TRACK_PEAK 0.8\nINDEX 01 00:00:00\n\
        TRACK 02 AUDIO\nPERFORMER \"Guest\"\nINDEX 00 00:01:50\nINDEX 01 00:02:00\n\
        TRACK 03 AUDIO\nTITLE \"Paper Boats\"\nINDEX 01 00:04:37\n";

    #[test]
    fn expands_ranges_and_metadata() {
        let tmp = Temp::new("expand");
        wav(&tmp.at("image.wav"), 6);
        let cue = tmp.at("album.cue");
        std::fs::write(&cue, SHEET).expect("cue");
        let tracks = expand_cue(&cue).expect("expand");
        assert_eq!(tracks.len(), 3);
        let image = tmp.at("image.wav").to_string_lossy().into_owned();
        let ranges: Vec<(u32, u64, Option<u64>, u64)> = tracks
            .iter()
            .map(|t| (t.subsong, t.start_ms, t.end_ms, t.duration_ms))
            .collect();
        assert_eq!(
            ranges,
            [
                (1, 0, Some(2000), 2000),
                (2, 2000, Some(4493), 2493),
                (3, 4493, None, 1507)
            ]
        );
        let t = &tracks[0];
        assert_eq!(t.path, image);
        assert_eq!(t.key(), format!("{image}#1"));
        assert_eq!(
            (t.title.as_str(), t.artist.as_str(), t.album.as_str()),
            ("Harbour Lights", "Northern Static", "Low Tide Radio")
        );
        assert_eq!(
            (t.album_artist.as_str(), t.genre.as_str(), t.date.as_str()),
            ("Northern Static", "Indie Rock", "2019")
        );
        assert_eq!(
            (t.track_no, t.track_total, t.disc_no, t.disc_total),
            (1, 3, 1, 2)
        );
        assert_eq!((t.rg_track_gain, t.rg_track_peak), (Some(-8.25), Some(0.8)));
        assert_eq!((t.rg_album_gain, t.rg_album_peak), (Some(-7.5), Some(0.9)));
        assert_eq!((t.samplerate, t.channels, t.bits), (8000, 1, 16));
        // Track 2 has no title but its own performer.
        assert_eq!(
            (tracks[1].title.as_str(), tracks[1].artist.as_str()),
            ("Track 02", "Guest")
        );
        assert_eq!(tracks[1].rg_track_gain, None);
        // Size and mtime cover the image and the sheet.
        let image_size = std::fs::metadata(tmp.at("image.wav")).expect("meta").len();
        let cue_size = std::fs::metadata(&cue).expect("meta").len();
        assert_eq!(t.size, image_size + cue_size);
        assert_eq!(tracks_for_image(&cue, &tmp.at("image.wav")), Ok(tracks));
    }

    #[test]
    fn image_names_resolve_loosely() {
        let tmp = Temp::new("resolve");
        wav(&tmp.at("Album.flac.wav"), 1);
        wav(&tmp.at("Other.WAV"), 1);
        assert_eq!(
            resolve_file(&tmp.0, "other.wav").map(|p| p.exists()),
            Some(true)
        );
        // Same stem, other audio extension.
        assert_eq!(
            resolve_file(&tmp.0, "Other.flac")
                .and_then(|p| p.file_name().map(|n| n.to_os_string())),
            Some("Other.WAV".into())
        );
        assert_eq!(resolve_file(&tmp.0, "missing.flac"), None);
        // Only the whole stem counts: `Album.flac.wav` is not an `Album.*`.
        assert_eq!(resolve_file(&tmp.0, "Album.ape"), None);
        assert_eq!(
            resolve_file(&tmp.0, "album.FLAC.wav").map(|p| p.exists()),
            Some(true)
        );
        assert_eq!(resolve_file(&tmp.0, "  "), None);
        let abs = tmp.at("Other.WAV").to_string_lossy().into_owned();
        assert!(resolve_file(Path::new(r"C:\elsewhere"), &abs).is_some());
    }

    #[test]
    fn missing_images_and_bad_sheets_are_errors() {
        let tmp = Temp::new("errors");
        let cue = tmp.at("x.cue");
        std::fs::write(
            &cue,
            "FILE \"gone.wav\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n",
        )
        .expect("cue");
        assert_eq!(
            expand_cue(&cue),
            Err("image file not found: gone.wav".into())
        );
        std::fs::write(&cue, "REM nothing\n").expect("cue");
        assert_eq!(
            expand_cue(&cue),
            Err("the CUE sheet has no FILE entry".into())
        );
        assert_eq!(
            expand_cue(&tmp.at("none.cue")),
            Err("file not found".into())
        );
        std::fs::write(
            &cue,
            "FILE \"a.bin\" BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n",
        )
        .expect("cue");
        assert_eq!(
            expand_cue(&cue),
            Err("the CUE sheet has no audio tracks".into())
        );
    }

    #[test]
    fn folder_claims_take_images_once() {
        let tmp = Temp::new("claims");
        for name in ["album.flac", "single.wav", "01.wav", "02.wav"] {
            wav(&tmp.at(name), 1);
        }
        let two = "FILE \"album.wav\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\nTRACK 02 AUDIO\n\
                   INDEX 01 00:00:50\n";
        std::fs::write(tmp.at("a.cue"), two).expect("cue");
        std::fs::write(tmp.at("b.cue"), two).expect("cue");
        // One track per file: a per-track rip, nothing taken over.
        std::fs::write(
            tmp.at("rip.cue"),
            "FILE \"01.wav\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n\
             FILE \"02.wav\" WAVE\nTRACK 02 AUDIO\nINDEX 01 00:00:00\n",
        )
        .expect("cue");
        std::fs::write(tmp.at("junk.cue"), b"\x00\x01").expect("cue");
        let sheets: Vec<PathBuf> = ["rip.cue", "b.cue", "junk.cue", "a.cue"]
            .iter()
            .map(|n| tmp.at(n))
            .collect();
        let audio: Vec<PathBuf> = ["01.wav", "02.wav", "album.flac", "single.wav"]
            .iter()
            .map(|n| tmp.at(n))
            .collect();
        assert_eq!(
            folder_claims(&sheets, &audio),
            vec![Claim {
                sheet: tmp.at("a.cue"),
                images: vec![tmp.at("album.flac")],
            }]
        );
        assert_eq!(
            sheets_for_image(&tmp.at("album.flac")),
            vec![tmp.at("a.cue"), tmp.at("b.cue")]
        );
        assert_eq!(sheets_for_image(&tmp.at("01.wav")), vec![tmp.at("rip.cue")]);
        let mut files = audio.clone();
        hide_described(&mut files, &[tmp.at("rip.cue")]);
        assert_eq!(files, vec![tmp.at("album.flac"), tmp.at("single.wav")]);
    }

    #[test]
    fn refresh_and_find_track() {
        let tmp = Temp::new("refresh");
        wav(&tmp.at("image.wav"), 6);
        std::fs::write(tmp.at("album.cue"), SHEET).expect("cue");
        let all = refresh(&tmp.at("image.wav"));
        assert_eq!(
            all.iter().map(|t| t.subsong).collect::<Vec<_>>(),
            [0, 1, 2, 3]
        );
        assert_eq!(all[0].start_ms, 0);
        let two = find_track(&tmp.at("image.wav"), 2).expect("track 2");
        assert_eq!((two.start_ms, two.end_ms), (2000, Some(4493)));
        assert_eq!(find_track(&tmp.at("image.wav"), 9), None);
        assert_eq!(find_track(&tmp.at("image.wav"), 0), None);
        assert!(refresh(&tmp.at("gone.wav")).is_empty());
        assert_eq!(refresh(&tmp.at("album.cue")).len(), 3);
        // The image alone (no sheet next to it) is one plain track.
        std::fs::remove_file(tmp.at("album.cue")).expect("rm");
        assert_eq!(read_tracks(&tmp.at("image.wav")).map(|t| t.len()), Ok(1));
    }

    fn flac(path: &Path, seconds: usize) {
        write_flac(path, 44_100, 1, Pcm::I16, &vec![0.0; 44_100 * seconds]).expect("flac");
    }

    #[test]
    fn embedded_cuesheet_block_and_comment() {
        let tmp = Temp::new("embedded");
        let path = tmp.at("image.flac");
        flac(&path, 3);
        let plain = read::read(&path).expect("read");
        assert_eq!(embedded_tracks(&path, &plain), None);
        // Binary block: tracks at 0 s, 1 s, 2.5 s; lead-out at 3 s.
        let block = flac_cuesheet(&[(1, 0), (2, 44_100), (3, 110_250)], 132_300);
        flac_add_metadata(
            &path,
            &[("ALBUM", "Tape"), ("CUE_TRACK02_TITLE", "Second")],
            &[(5, block)],
        )
        .expect("metadata");
        let image = read::read(&path).expect("read");
        assert_eq!(image.duration_ms, 3000);
        let t = embedded_tracks(&path, &image).expect("tracks");
        let summary: Vec<(u32, &str, u64, Option<u64>, u64)> = t
            .iter()
            .map(|t| {
                (
                    t.subsong,
                    t.title.as_str(),
                    t.start_ms,
                    t.end_ms,
                    t.duration_ms,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (1, "Track 01", 0, Some(1000), 1000),
                (2, "Second", 1000, Some(2500), 1500),
                (3, "Track 03", 2500, None, 500)
            ]
        );
        assert_eq!(t[0].album, "Tape");
        assert_eq!(t[0].size, image.size);
        assert_eq!(read_file(&path).map(|t| t.len()), Ok(3));
        // A CUESHEET comment wins over the block.
        let text = "PERFORMER \"Band\"\nTITLE \"Live\"\nFILE \"orig.wav\" WAVE\nTRACK 01 AUDIO\n\
                    TITLE \"Intro\"\nINDEX 01 00:00:00\nTRACK 02 AUDIO\nTITLE \"Outro\"\n\
                    INDEX 01 00:02:00\n";
        flac_add_metadata(&path, &[("CUESHEET", text)], &[]).expect("metadata");
        let image = read::read(&path).expect("read");
        let t = embedded_tracks(&path, &image).expect("tracks");
        assert_eq!(
            t.iter()
                .map(|t| (
                    t.title.as_str(),
                    t.artist.as_str(),
                    t.album.as_str(),
                    t.start_ms
                ))
                .collect::<Vec<_>>(),
            [
                ("Intro", "Band", "Live", 0),
                ("Outro", "Band", "Live", 2000)
            ]
        );
        // One track only: the file stays whole.
        let single = tmp.at("single.flac");
        flac(&single, 1);
        flac_add_metadata(&single, &[], &[(5, flac_cuesheet(&[(1, 0)], 44_100))]).expect("meta");
        let image = read::read(&single).expect("read");
        assert_eq!(embedded_tracks(&single, &image), None);
        assert_eq!(read_file(&single).map(|t| t[0].subsong), Ok(0));
    }

    #[test]
    fn cuesheet_block_parsing() {
        let block = flac_cuesheet(&[(1, 588), (2, 44_100)], 88_200);
        assert_eq!(cuesheet_points(&block), Some(vec![(1, 588), (2, 44_100)]));
        assert_eq!(cuesheet_points(&block[..100]), None);
        assert_eq!(cuesheet_points(&block[..block.len() - 1]), None);
    }

    #[test]
    fn helpers() {
        assert_eq!(gain(Some(" -6.5 dB")), Some(-6.5));
        assert_eq!(gain(Some("+1.25db")), Some(1.25));
        assert_eq!(gain(Some("2")), Some(2.0));
        assert_eq!(gain(Some("x")), None);
        assert_eq!(number_pair(Some("2/3")), (2, 3));
        assert_eq!(number_pair(Some(" 4 ")), (4, 0));
        assert_eq!(number_pair(None), (0, 0));
        assert!(is_cue(Path::new(r"C:\a\B.CUE")));
        assert!(!is_cue(Path::new(r"C:\a\b.cue.bak")));
        assert!(same_path(
            Path::new(r"C:\Müzik\A.flac"),
            Path::new("c:/MÜZIK/a.FLAC")
        ));
        assert_eq!(
            local_name(Path::new(r"C:\x"), "a.flac").as_deref(),
            Some("a.flac")
        );
        assert_eq!(
            local_name(Path::new(r"C:\x"), r"C:\X\a.flac").as_deref(),
            Some("a.flac")
        );
        assert_eq!(local_name(Path::new(r"C:\x"), r"CD1\a.flac"), None);
        assert_eq!(local_name(Path::new(r"C:\x"), r"C:\y\a.flac"), None);
        let comments = vorbis_comments(&[
            3, 0, 0, 0, b'v', b'e', b'n', 2, 0, 0, 0, 5, 0, 0, 0, b'a', b'=', b'B', b'=', b'c', 9,
            0, 0, 0, b'x',
        ]);
        assert_eq!(comments, vec![("A".into(), "B=c".into())]);
    }
}

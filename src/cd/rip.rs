//! Ripping: the chosen tracks of a disc are read ([`super::reader`]: offset
//! correction, secure mode), checked against AccurateRip, encoded with the
//! converter's encoders into a temporary file next to the destination,
//! tagged with the tag writer (and the cover) and renamed into place — a
//! failed or cancelled track never leaves a partial file under its name. A
//! track that fails is reported and the others go on. A plain-text log (in
//! English, like other rippers' logs) can be written next to the files.

use super::access::Session;
use super::accuraterip::{self, ArCrc, ArStatus, Lookup};
use super::drive::CdError;
use super::reader::{ReadOptions, ReadStats, Reader};
use super::toc::{msf_text, Toc};
use super::{SECTOR_BYTES, SECTOR_FRAMES};
use crate::library::track::TrackInfo;
use crate::net::http::Http;
use crate::tags::write::Edit;
use crate::transcode::convert::{self, Codec, Existing};
use crate::transcode::TranscodeError;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// One track to rip.
#[derive(Clone, Debug, PartialEq)]
pub struct RipTrack {
    pub number: u8,
    /// Its tags.
    pub info: TrackInfo,
    pub dest: PathBuf,
    pub isrc: String,
    pub mb_track: String,
    pub mb_recording: String,
}

/// A rip.
#[derive(Clone, Debug, PartialEq)]
pub struct RipPlan {
    pub tracks: Vec<RipTrack>,
    pub codec: Codec,
    pub quality: u32,
    pub read: ReadOptions,
    pub accuraterip: bool,
    pub write_log: bool,
    /// Front cover to embed and save as `cover.<ext>` in the album folder.
    pub cover: Option<Vec<u8>>,
    pub release_id: String,
    pub release_group_id: String,
    pub barcode: String,
}

/// Plans the rip of `tracks` (their tags, and the disc track each one is):
/// destinations from `template`
/// under `folder` with the codec's extension, unique within the rip and
/// against existing files (an earlier rip is never overwritten). Tracks the
/// template gives no name are left out (their indices in the second list).
pub fn plan_tracks(
    tracks: &[(TrackInfo, super::meta::TrackMeta)],
    folder: &Path,
    template: &str,
    codec: Codec,
) -> (Vec<RipTrack>, Vec<usize>) {
    let infos: Vec<TrackInfo> = tracks.iter().map(|(t, _)| t.clone()).collect();
    let (jobs, unnamed) = convert::plan(&infos, folder, template, codec, Existing::KeepBoth);
    let mut out = Vec::new();
    let mut j = jobs.into_iter();
    for (i, (info, meta)) in tracks.iter().enumerate() {
        if unnamed.contains(&i) {
            continue;
        }
        let Some(job) = j.next() else {
            break;
        };
        out.push(RipTrack {
            // The disc's track; the tags may number it otherwise.
            number: meta.number,
            info: info.clone(),
            dest: job.dest,
            isrc: meta.isrc.clone(),
            mb_track: meta.mb_track.clone(),
            mb_recording: meta.mb_recording.clone(),
        });
    }
    (out, unnamed)
}

/// What the AccurateRip lookup gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArLookup {
    /// Switched off, or no network.
    Off,
    Found(Vec<accuraterip::ArPressing>),
    NotFound,
    Failed(String),
}

/// One track's result.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackResult {
    pub number: u8,
    pub title: String,
    /// The file written.
    pub path: Option<PathBuf>,
    pub error: Option<String>,
    /// The audio is there but the tags could not be written.
    pub warning: Option<String>,
    pub stats: ReadStats,
    pub ar_v1: u32,
    pub ar_v2: u32,
    pub ar: ArStatus,
}

impl TrackResult {
    pub fn ok(&self) -> bool {
        self.error.is_none()
    }
}

/// What a rip reports while it runs.
#[derive(Clone, Debug, PartialEq)]
pub enum RipEvent {
    /// The AccurateRip lookup finished.
    Lookup(ArLookup),
    /// Plan index `track` started.
    Started(usize),
    /// Done fraction (0–1) of plan index `track`.
    Progress(usize, f32),
    Done(usize, TrackResult),
}

/// The whole rip's result.
#[derive(Clone, Debug, PartialEq)]
pub struct RipOutcome {
    pub results: Vec<TrackResult>,
    pub lookup: ArLookup,
    /// The log file written.
    pub log: Option<PathBuf>,
    pub log_error: Option<String>,
    pub cancelled: bool,
}

/// Rips `plan` from `session`'s disc with read offset correction `offset`
/// (also in `plan.read`). `http`: for AccurateRip (none: not asked).
pub fn rip(
    session: &Session,
    plan: &RipPlan,
    http: Option<&dyn Http>,
    cancel: &AtomicBool,
    events: &mut dyn FnMut(RipEvent),
) -> RipOutcome {
    let toc = &session.toc;
    let lookup = match (plan.accuraterip, http) {
        (true, Some(http)) => match accuraterip::fetch(http, &accuraterip::ids(toc)) {
            Ok(Lookup::Found(p)) => ArLookup::Found(p),
            Ok(Lookup::NotFound) => ArLookup::NotFound,
            Err(e) => ArLookup::Failed(e.to_string()),
        },
        _ => ArLookup::Off,
    };
    events(RipEvent::Lookup(lookup.clone()));
    let audio: Vec<u8> = toc.audio_tracks().map(|t| t.number).collect();
    let mut results = Vec::new();
    let mut cancelled = false;
    for (i, track) in plan.tracks.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        events(RipEvent::Started(i));
        let index = audio.iter().position(|&n| n == track.number);
        let mut result = rip_track(session, plan, track, index, audio.len(), cancel, &mut |f| {
            events(RipEvent::Progress(i, f))
        });
        if let (Some(index), ArLookup::Found(p), true) = (index, &lookup, result.ok()) {
            result.ar = accuraterip::verify(p, index, result.ar_v1, result.ar_v2);
        } else if matches!(lookup, ArLookup::NotFound) && result.ok() {
            result.ar = ArStatus::NotInDatabase;
        }
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
        }
        events(RipEvent::Done(i, result.clone()));
        results.push(result);
        if cancelled {
            break;
        }
    }
    if let Some(cover) = &plan.cover {
        save_cover(plan, cover, &results);
    }
    let mut outcome = RipOutcome {
        results,
        lookup,
        log: None,
        log_error: None,
        cancelled,
    };
    if plan.write_log && !outcome.results.is_empty() {
        if let Some(path) = log_path(plan) {
            let text = log_text(session, plan, &outcome, crate::sys::time::local_now());
            match write_file(&path, text.as_bytes()) {
                Ok(()) => outcome.log = Some(path),
                Err(e) => outcome.log_error = Some(e.to_string()),
            }
        }
    }
    outcome
}

/// Reads, encodes and tags one track.
fn rip_track(
    session: &Session,
    plan: &RipPlan,
    track: &RipTrack,
    index: Option<usize>,
    audio_count: usize,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> TrackResult {
    let mut result = TrackResult {
        number: track.number,
        title: track.info.title.clone(),
        path: None,
        error: None,
        warning: None,
        stats: ReadStats::default(),
        ar_v1: 0,
        ar_v2: 0,
        ar: ArStatus::Unknown,
    };
    let fail = |mut r: TrackResult, e: String| {
        r.error = Some(e);
        r
    };
    let toc: &Toc = &session.toc;
    let Some((start, end)) = toc.span(track.number) else {
        return fail(result, CdError::NoTrack(track.number).to_string());
    };
    let frames = u64::from(end - start) * SECTOR_FRAMES as u64;
    let dest = &track.dest;
    if let Some(parent) = dest.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return fail(result, e.to_string());
        }
    }
    let temp = convert::temp_path(dest);
    let _ = std::fs::remove_file(&temp);
    let spec = super::decoder::cd_spec();
    let mut enc =
        match convert::create_encoder(&temp, plan.codec, plan.quality, &spec, Some(frames)) {
            Ok(e) => e,
            Err(e) => {
                let _ = std::fs::remove_file(&temp);
                return fail(result, encoder_error(&e));
            }
        };
    let mut crc = ArCrc::new(
        frames,
        index == Some(0),
        index.is_some_and(|i| i + 1 == audio_count),
    );
    let mut samples: Vec<f32> = Vec::new();
    let total = end - start;
    let read = session.with_drive(|drive| {
        let mut reader = Reader::new(drive, toc.leadout, plan.read);
        reader.read_range(
            start,
            end,
            cancel,
            &mut |bytes| {
                crc.update(bytes);
                samples.clear();
                samples.extend(
                    bytes
                        .chunks_exact(2)
                        .map(|s| f32::from(i16::from_le_bytes([s[0], s[1]])) / 32_768.0),
                );
                enc.write(&samples).map_err(|e| encoder_error(&e))
            },
            &mut |done| progress(done as f32 / total.max(1) as f32),
        )
    });
    let stats = match read {
        Ok(stats) => stats,
        Err(e) => {
            drop(enc);
            let _ = std::fs::remove_file(&temp);
            return fail(result, e.to_string());
        }
    };
    result.stats = stats;
    (result.ar_v1, result.ar_v2) = crc.finish();
    if let Err(e) = enc.finish() {
        let _ = std::fs::remove_file(&temp);
        return fail(result, encoder_error(&e));
    }
    if cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(&temp);
        return fail(result, CdError::Cancelled.to_string());
    }
    let edits = tag_edits(plan, track);
    if !edits.is_empty() && crate::tags::write::is_writable(&temp) {
        result.warning = crate::tags::write::write(&temp, &edits).err();
    }
    if let Err(e) = std::fs::rename(&temp, dest) {
        let _ = std::fs::remove_file(&temp);
        return fail(result, e.to_string());
    }
    progress(1.0);
    result.path = Some(dest.clone());
    result
}

fn encoder_error(e: &TranscodeError) -> String {
    match e {
        TranscodeError::Io(e) => e.to_string(),
        other => other.to_string(),
    }
}

/// The tags of a ripped track: its fields, the MusicBrainz IDs and ISRC when
/// known, and the cover.
pub fn tag_edits(plan: &RipPlan, track: &RipTrack) -> Vec<Edit> {
    use crate::tags::musicbrainz as mb;
    let t = &track.info;
    let mut edits = Vec::new();
    let mut set = |name: &str, value: String| {
        if !value.trim().is_empty() {
            edits.push(Edit::Set {
                name: name.to_string(),
                values: vec![value.trim().to_string()],
            });
        }
    };
    let num = |n: u32| if n > 0 { n.to_string() } else { String::new() };
    set("Title", t.title.clone());
    set("Artist", t.artist.clone());
    set("Album", t.album.clone());
    set("Album artist", t.album_artist.clone());
    set("Date", t.date.clone());
    set("Genre", t.genre.clone());
    set("Track number", num(t.track_no));
    set("Total tracks", num(t.track_total));
    set("Disc number", num(t.disc_no));
    set("Total discs", num(t.disc_total));
    set("ISRC", track.isrc.clone());
    set(mb::MUSICBRAINZ_ALBUMID, plan.release_id.clone());
    set(
        mb::MUSICBRAINZ_RELEASEGROUPID,
        plan.release_group_id.clone(),
    );
    set(mb::MUSICBRAINZ_RELEASETRACKID, track.mb_track.clone());
    set(mb::MUSICBRAINZ_TRACKID, track.mb_recording.clone());
    set("BARCODE", plan.barcode.clone());
    if let Some(cover) = &plan.cover {
        if crate::art::musicbrainz::sniff_image(cover).is_some() {
            edits.push(Edit::Cover {
                data: cover.clone(),
            });
        }
    }
    edits
}

/// Saves the cover as `cover.<ext>` in the folder of the first ripped file,
/// unless the folder already has a cover image.
fn save_cover(plan: &RipPlan, cover: &[u8], results: &[TrackResult]) {
    let Some(dir) = results
        .iter()
        .find_map(|r| r.path.as_ref())
        .and_then(|p| p.parent())
    else {
        return;
    };
    let ext = match crate::art::musicbrainz::sniff_image(cover) {
        Some("image/png") => "png",
        Some("image/jpeg") => "jpg",
        _ => return,
    };
    let album = plan.tracks.first().map_or("", |t| t.info.album.as_str());
    if crate::art::local::folder_image(dir, album, false).is_some() {
        return;
    }
    if let Err(e) = write_file(&dir.join(format!("cover.{ext}")), cover) {
        crate::log_warn!("rip cover: {e}");
    }
}

/// Writes `bytes` to `path` through a temporary file beside it.
fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// `<album>.log` in the folder of the first track.
fn log_path(plan: &RipPlan) -> Option<PathBuf> {
    let first = plan.tracks.first()?;
    let dir = first.dest.parent()?;
    let name = crate::art::local::safe_name(&first.info.album);
    let name = if name.is_empty() {
        "Audio CD".to_string()
    } else {
        name
    };
    Some(dir.join(format!("{name}.log")))
}

fn hex(v: u32) -> String {
    format!("{v:08X}")
}

/// The verdict as the log and the rip window write it (English for the log).
pub fn ar_text_en(status: ArStatus) -> String {
    match status {
        ArStatus::Unknown => "AccurateRip: not checked".into(),
        ArStatus::NotInDatabase => "AccurateRip: disc not in the database".into(),
        ArStatus::Accurate {
            confidence,
            version,
        } => format!("Accurately ripped (confidence {confidence}) [AR v{version}]"),
        ArStatus::Mismatch { total } => {
            format!("Not accurately ripped (no match; {total} submissions in the database)")
        }
    }
}

/// The log's text.
pub fn log_text(
    session: &Session,
    plan: &RipPlan,
    outcome: &RipOutcome,
    when: crate::sys::time::LocalTime,
) -> String {
    let toc = &session.toc;
    let mut s = String::new();
    let first = plan.tracks.first().map(|t| &t.info);
    let _ = writeln!(
        s,
        "Lorem {} \u{2014} audio CD rip log",
        crate::build_info::VERSION
    );
    let _ = writeln!(
        s,
        "{:04}-{:02}-{:02} {:02}:{:02}",
        when.year, when.month, when.day, when.hour, when.minute
    );
    let _ = writeln!(s);
    if let Some(t) = first {
        let artist = if t.album_artist.is_empty() {
            &t.artist
        } else {
            &t.album_artist
        };
        let _ = writeln!(s, "Disc:              {artist} \u{2014} {}", t.album);
    }
    let model = if session.model.is_empty() {
        "unknown model"
    } else {
        &session.model
    };
    let _ = writeln!(s, "Drive:             {}: {model}", session.letter);
    let _ = writeln!(s, "Read offset:       {:+}", plan.read.offset);
    let mode = if plan.read.secure && plan.read.passes > 1 {
        format!(
            "secure ({} reads per sector, up to {} re-reads)",
            plan.read.passes, plan.read.max_rereads
        )
    } else {
        "burst".to_string()
    };
    let _ = writeln!(s, "Read mode:         {mode}");
    let _ = writeln!(
        s,
        "C2 pointers:       {}",
        if plan.read.c2 { "on" } else { "off" }
    );
    let _ = writeln!(
        s,
        "Format:            {} (quality {})",
        plan.codec.name(),
        plan.quality
    );
    let _ = writeln!(s, "MusicBrainz disc:  {}", session.disc_id);
    let ids = accuraterip::ids(toc);
    let _ = writeln!(
        s,
        "AccurateRip disc:  {:03}-{:08x}-{:08x}-{:08x}",
        ids.tracks, ids.id1, ids.id2, ids.cddb
    );
    let lookup = match &outcome.lookup {
        ArLookup::Off => "not asked".to_string(),
        ArLookup::Found(p) => format!("{} pressing(s) in the database", p.len()),
        ArLookup::NotFound => "disc not in the database".to_string(),
        ArLookup::Failed(e) => format!("lookup failed ({e})"),
    };
    let _ = writeln!(s, "AccurateRip:       {lookup}");
    let _ = writeln!(s);
    let _ = writeln!(s, "TOC");
    let _ = writeln!(
        s,
        "  Track  Start       Length      Start sector  End sector"
    );
    for t in &toc.tracks {
        let (len, end) = match toc.span(t.number) {
            Some((a, b)) => (msf_text(b - a), (b - 1).to_string()),
            None => ("data".to_string(), "-".to_string()),
        };
        let _ = writeln!(
            s,
            "  {:>5}  {:<10}  {:<10}  {:>12}  {:>10}",
            t.number,
            msf_text(t.start),
            len,
            t.start,
            end
        );
    }
    let htoa = toc.hidden_track_one();
    if htoa > 0 {
        let _ = writeln!(
            s,
            "Hidden audio before track 1: {} ({htoa} sectors), not ripped",
            msf_text(htoa)
        );
    }
    if toc.is_enhanced() {
        let _ = writeln!(
            s,
            "Enhanced CD: the data session is not ripped; audio ends at sector {}",
            toc.audio_leadout() - 1
        );
    }
    for t in &toc.tracks {
        if t.is_audio() && t.pre_emphasis() {
            let _ = writeln!(s, "Track {} has pre-emphasis (stored as read)", t.number);
        }
    }
    let _ = writeln!(s);
    for r in &outcome.results {
        let _ = writeln!(s, "Track {:02}  {}", r.number, r.title);
        if let Some(p) = &r.path {
            let _ = writeln!(s, "  File:        {}", p.display());
        }
        let _ = writeln!(s, "  Test CRC:    {}", hex(r.stats.test_crc));
        let _ = writeln!(s, "  Copy CRC:    {}", hex(r.stats.copy_crc));
        let _ = writeln!(s, "  Re-reads:    {}", r.stats.rereads);
        if r.stats.c2_unsupported {
            let _ = writeln!(s, "  C2:          not supported by the drive");
        } else if plan.read.c2 {
            let _ = writeln!(s, "  C2 errors:   {}", r.stats.c2_errors);
        }
        let start = toc.span(r.number).map_or(0, |(a, _)| a);
        let suspicious = if r.stats.suspicious.is_empty() {
            "none".to_string()
        } else {
            r.stats
                .suspicious
                .iter()
                .map(|&lba| msf_text(lba.saturating_sub(start)))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let _ = writeln!(s, "  Suspicious:  {suspicious}");
        if r.stats.read_errors > 0 {
            let _ = writeln!(
                s,
                "  Unreadable:  {} sector(s), silence",
                r.stats.read_errors
            );
        }
        let _ = writeln!(s, "  AccurateRip: v1 {}  v2 {}", hex(r.ar_v1), hex(r.ar_v2));
        let _ = writeln!(s, "  {}", ar_text_en(r.ar));
        if let Some(w) = &r.warning {
            let _ = writeln!(s, "  Tags:        {w}");
        }
        match &r.error {
            Some(e) => {
                let _ = writeln!(s, "  Error:       {e}");
            }
            None if r.stats.suspicious.is_empty() => {
                let _ = writeln!(s, "  Copy OK");
            }
            None => {
                let _ = writeln!(s, "  Copy finished with suspicious positions");
            }
        }
        let _ = writeln!(s);
    }
    let ok = outcome.results.iter().filter(|r| r.ok()).count();
    let accurate = outcome
        .results
        .iter()
        .filter(|r| matches!(r.ar, ArStatus::Accurate { .. }))
        .count();
    let failed = outcome.results.len() - ok;
    let _ = writeln!(
        s,
        "{ok} of {} track(s) ripped, {accurate} accurately, {failed} with errors{}",
        plan.tracks.len(),
        if outcome.cancelled { "; cancelled" } else { "" }
    );
    s.replace('\n', "\r\n")
}

/// Bytes of audio of `sectors`.
pub fn audio_bytes(sectors: u32) -> u64 {
    u64::from(sectors) * SECTOR_BYTES as u64
}

#[cfg(test)]
mod tests {
    use super::super::access::CdAccess;
    use super::super::drive::{MockDisc, MockDrive, MockOpener};
    use super::super::meta::DiscMeta;
    use super::*;
    use crate::net::http::MockHttp;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lorem-rip-{name}-{}-{}",
            std::process::id(),
            crate::sys::time::ticks_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn setup(disc: MockDisc) -> (CdAccess, MockDrive) {
        let drive = MockDrive::new('D', Some(disc));
        let access = CdAccess::new(Box::new(MockOpener {
            drives: vec![drive.clone()],
        }));
        (access, drive)
    }

    fn plan_for(session: &Session, dir: &Path, codec: Codec) -> RipPlan {
        let meta = DiscMeta::from_cd_text(&session.toc, &session.cd_text);
        let tracks: Vec<(TrackInfo, super::super::meta::TrackMeta)> = meta
            .tracks
            .iter()
            .map(|t| (meta.track_info(session, t.number), t.clone()))
            .collect();
        let (tracks, unnamed) = plan_tracks(
            &tracks,
            dir,
            crate::library::naming::DEFAULT_TEMPLATE,
            codec,
        );
        assert!(unnamed.is_empty());
        RipPlan {
            tracks,
            codec,
            quality: codec.default_quality(),
            read: ReadOptions::default(),
            accuraterip: true,
            write_log: true,
            cover: None,
            release_id: String::new(),
            release_group_id: String::new(),
            barcode: String::new(),
        }
    }

    /// The decoded audio of a ripped file, as 16-bit bytes.
    fn decoded(path: &Path) -> Vec<u8> {
        let mut dec = crate::audio::decoder::open(path).unwrap();
        let mut out = Vec::new();
        let mut buf = vec![0.0f32; 8192];
        loop {
            let n = dec.read(&mut buf).unwrap();
            if n == 0 {
                return out;
            }
            for &s in &buf[..n * 2] {
                let v = (s * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16;
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
    }

    #[test]
    fn rips_a_mock_disc_to_tagged_flac_with_a_log_and_accuraterip() {
        let disc = MockDisc::demo();
        let (access, _) = setup(disc.clone());
        let session = access.session('D').unwrap();
        let dir = temp_dir("flac");
        let plan = plan_for(&session, &dir, Codec::Flac);
        // The database knows the disc: the checksums of a correct rip.
        let toc = &session.toc;
        let mut entries = Vec::new();
        for (i, n) in [1u8, 2, 3].iter().enumerate() {
            let (a, b) = toc.span(*n).unwrap();
            let mut c = ArCrc::new(toc.frames(*n), i == 0, i == 2);
            c.update(&disc.frames(i64::from(a) * 588, i64::from(b) * 588));
            let (_, v2) = c.finish();
            entries.push(accuraterip::ArEntry {
                confidence: 7,
                crc: v2,
                crc450: 0,
            });
        }
        // Track 3's entry is wrong: "not accurate".
        entries[2].crc ^= 1;
        let http = MockHttp::new();
        let ids = accuraterip::ids(toc);
        http.on_with_headers(
            &accuraterip::url(&ids),
            200,
            &[],
            &accuraterip::encode(&[accuraterip::ArPressing {
                ids,
                tracks: entries,
            }]),
        );
        let mut events = Vec::new();
        let outcome = rip(
            &session,
            &plan,
            Some(&http),
            &AtomicBool::new(false),
            &mut |e| events.push(e),
        );
        assert!(!outcome.cancelled);
        assert_eq!(outcome.results.len(), 3);
        for (r, n) in outcome.results.iter().zip(1u8..) {
            assert!(r.ok(), "{r:?}");
            let path = r.path.as_ref().unwrap();
            assert!(path.exists());
            assert!(path.starts_with(dir.join("Northern Static").join("Low Tide Radio")));
            // Bit-exact audio.
            let (a, b) = toc.span(n).unwrap();
            assert_eq!(
                decoded(path),
                disc.frames(i64::from(a) * 588, i64::from(b) * 588),
                "track {n}"
            );
            assert_eq!(r.stats.test_crc, r.stats.copy_crc);
            // Tags.
            let tags = crate::tags::read::read(path).unwrap();
            assert_eq!(tags.track_no, u32::from(n));
            assert_eq!(tags.track_total, 3);
            assert_eq!(tags.album, "Low Tide Radio");
            assert_eq!(tags.artist, "Northern Static");
            assert!(tags.lossless);
        }
        assert_eq!(
            outcome.results[0].ar,
            ArStatus::Accurate {
                confidence: 7,
                version: 2
            }
        );
        assert_eq!(outcome.results[2].ar, ArStatus::Mismatch { total: 7 });
        let name = |p: &Option<PathBuf>| {
            p.as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
        };
        assert_eq!(
            name(&outcome.results[1].path).as_deref(),
            Some("02 Undertow.flac")
        );
        // The log.
        let log = outcome.log.clone().unwrap();
        assert_eq!(log.file_name().unwrap(), "Low Tide Radio.log");
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(
            text.contains("Accurately ripped (confidence 7) [AR v2]"),
            "{text}"
        );
        assert!(text.contains("Not accurately ripped"));
        assert!(text.contains(&format!(
            "Copy CRC:    {}",
            hex(outcome.results[0].stats.copy_crc)
        )));
        assert!(text.contains("Drive:             D: LOREM MOCK-DRIVE"));
        assert!(text.contains("\r\n"));
        // Events: lookup, then per track start … done.
        assert!(matches!(events[0], RipEvent::Lookup(ArLookup::Found(_))));
        assert!(matches!(events[1], RipEvent::Started(0)));
        assert!(matches!(events.last(), Some(RipEvent::Done(2, _))));
        // No temporary files are left.
        let leftovers: Vec<_> = walk(&dir)
            .into_iter()
            .filter(|p| p.to_string_lossy().contains(".converting"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        // A second rip keeps the first one's files.
        let again = plan_for(&session, &dir, Codec::Flac);
        assert_eq!(
            again.tracks[0].dest.file_name().unwrap(),
            "01 Harbour Lights (2).flac"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    out.extend(walk(&p));
                } else {
                    out.push(p);
                }
            }
        }
        out
    }

    #[test]
    fn errors_are_reported_per_track_and_the_rest_goes_on() {
        let disc = MockDisc::new(&[80, 60, 70], 4);
        let (access, drive) = setup(disc.clone());
        let session = access.session('D').unwrap();
        let dir = temp_dir("errors");
        let mut plan = plan_for(&session, &dir, Codec::Wav);
        plan.accuraterip = false;
        // Track 2: one sector unstable, one unreadable.
        drive.faults().unstable.push(100);
        drive.faults().errors.insert(120, 10_000);
        plan.read.max_rereads = 3;
        plan.read.retries = 1;
        // Track 3: its folder cannot be made (a file is in the way).
        let blocker = plan.tracks[2].dest.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&blocker).unwrap();
        plan.tracks[2].dest = blocker.join("x").join("03.wav");
        std::fs::write(blocker.join("x"), b"file").unwrap();
        let outcome = rip(&session, &plan, None, &AtomicBool::new(false), &mut |_| {});
        assert_eq!(outcome.lookup, ArLookup::Off);
        assert!(outcome.results[0].ok());
        let r = &outcome.results[1];
        assert!(r.ok(), "suspicious sectors do not fail the track");
        assert_eq!(r.stats.suspicious, vec![100, 120]);
        assert_eq!(r.stats.read_errors, 1);
        assert!(!outcome.results[2].ok());
        let log = std::fs::read_to_string(outcome.log.unwrap()).unwrap();
        assert!(log.contains("Suspicious:  0:00.20, 0:00.40"), "{log}");
        assert!(log.contains("Unreadable:  1 sector(s)"));
        assert!(log.contains("Error:"));
        assert!(log.contains("2 of 3 track(s) ripped, 0 accurately, 1 with errors"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_stops_without_partial_files() {
        let disc = MockDisc::new(&[400, 400], 4);
        let (access, _) = setup(disc);
        let session = access.session('D').unwrap();
        let dir = temp_dir("cancel");
        let mut plan = plan_for(&session, &dir, Codec::Flac);
        plan.accuraterip = false;
        let cancel = AtomicBool::new(false);
        let outcome = rip(&session, &plan, None, &cancel, &mut |e| {
            if matches!(e, RipEvent::Progress(0, f) if f > 0.3) {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert!(outcome.cancelled);
        assert_eq!(outcome.results.len(), 1);
        assert!(!outcome.results[0].ok());
        assert!(walk(&dir)
            .iter()
            .all(|p| !p.to_string_lossy().contains(".flac")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tag_edits_carry_the_ids_and_the_cover() {
        let disc = MockDisc::demo();
        let (access, _) = setup(disc);
        let session = access.session('D').unwrap();
        let mut plan = plan_for(&session, Path::new("C:\\Music"), Codec::Flac);
        plan.release_id = "rel".into();
        plan.cover = Some(b"\x89PNG\r\n\x1a\n....".to_vec());
        plan.tracks[0].isrc = "GBXYZ2600001".into();
        let edits = tag_edits(&plan, &plan.tracks[0]);
        let has = |name: &str, value: &str| {
            edits.iter().any(|e| {
                matches!(e, Edit::Set { name: n, values } if n == name && values == &[value.to_string()])
            })
        };
        assert!(has("Title", "Harbour Lights"));
        assert!(has("ISRC", "GBXYZ2600001"));
        assert!(has("MUSICBRAINZ_ALBUMID", "rel"));
        assert!(edits.iter().any(|e| matches!(e, Edit::Cover { .. })));
    }
}

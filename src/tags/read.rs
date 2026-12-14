//! Reading tags and stream properties into a [`TrackInfo`] (lofty, plus our own DSF /
//! DSDIFF reader). Several values of a field (separate items or frames, ID3v2.4 NUL
//! separators) are joined with `; ` (§11 "Çoklu değer" → `track_values`).

use super::fields::{
    self, FieldMap, ALBUM, ALBUM_ARTIST, ARTIST, COMMENT, COMPOSER, DATE, DISC, DISCS, GENRE,
    TITLE, TRACK, TRACKS,
};
use super::native::{self, Extras};
use crate::library::track::TrackInfo;
use lofty::file::FileType;
use std::path::Path;

/// File types added to playlists (§9). Formats whose decoder arrives later still get
/// listed; playing them reports `Cannot play: … (unsupported format)` until then.
/// `cue` (CUE sheets) is listed so that dialogs, drops and the folder watcher take
/// sheets; they become the virtual tracks of their images ([`super::cue`]).
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "flac", "mp3", "m4a", "m4b", "mp4", "aac", "ogg", "oga", "opus", "wav", "wave", "aif", "aiff",
    "aifc", "wv", "ape", "dsf", "dff", "cue",
];

pub fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| AUDIO_EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// Display codec name and whether it is lossless.
fn codec_of(ft: &FileType, bits: u16) -> (String, bool) {
    let (name, lossless) = match ft {
        FileType::Flac => ("FLAC", true),
        FileType::Mpeg => ("MP3", false),
        // ALAC reports its sample size; AAC has none.
        FileType::Mp4 if bits > 0 => ("ALAC", true),
        FileType::Mp4 | FileType::Aac => ("AAC", false),
        FileType::Vorbis => ("Vorbis", false),
        FileType::Opus => ("Opus", false),
        FileType::Speex => ("Speex", false),
        FileType::Wav | FileType::Aiff => ("PCM", true),
        FileType::Ape => ("APE", true),
        FileType::WavPack => ("WavPack", true),
        FileType::Mpc => ("Musepack", false),
        FileType::Custom(n) => (*n, false),
        _ => ("", false),
    };
    (name.to_string(), lossless)
}

/// WavPack: a hybrid (lossy) stream is lossless again when its `.wvc` correction file
/// sits next to it (the decoder then uses it). Reads the first block header's flags.
fn wavpack_lossless(path: &Path) -> bool {
    use std::io::Read;
    const HYBRID: u32 = 0x8;
    let mut head = [0u8; 4096];
    let n = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .unwrap_or(0);
    let head = &head[..n];
    let flags = head
        .windows(4)
        .position(|w| w == b"wvpk")
        .and_then(|i| head.get(i + 24..i + 28))
        .map(|f| u32::from_le_bytes([f[0], f[1], f[2], f[3]]));
    match flags {
        Some(f) if f & HYBRID != 0 => path.with_extension("wvc").is_file(),
        _ => true,
    }
}

/// `-6.53 dB` → −6.53.
fn parse_gain(s: Option<&str>) -> Option<f32> {
    let s = s?.trim();
    let s = s
        .strip_suffix("dB")
        .or_else(|| s.strip_suffix("db"))
        .unwrap_or(s);
    s.trim().parse().ok()
}

fn parse_peak(s: Option<&str>) -> Option<f32> {
    s?.trim().parse().ok()
}

/// The tag fields of tempo and key (Faz 44), as [`fields`] names them.
pub const BPM: &str = "BPM";
pub const INITIAL_KEY: &str = "INITIALKEY";

/// `128`, `127.5`, `127,5`, `128.00 BPM` → the tempo; 0 and nonsense are none.
fn parse_bpm(s: Option<&str>) -> Option<f32> {
    let s = s?.trim();
    let s = s
        .strip_suffix("BPM")
        .or_else(|| s.strip_suffix("bpm"))
        .unwrap_or(s)
        .trim()
        .replace(',', ".");
    let v: f32 = s.parse().ok()?;
    (v.is_finite() && v > 0.0 && v < 1000.0).then(|| (v * 10.0).round() / 10.0)
}

fn apply_fields(t: &mut TrackInfo, f: &FieldMap) {
    let text = |name: &str| f.get(name).map(|v| fields::join(v)).unwrap_or_default();
    let number = |name: &str| {
        f.get(name)
            .and_then(|v| v.first())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    t.title = text(TITLE);
    t.artist = text(ARTIST);
    t.album = text(ALBUM);
    t.album_artist = text(ALBUM_ARTIST);
    t.genre = text(GENRE);
    t.composer = text(COMPOSER);
    t.comment = text(COMMENT);
    t.date = f
        .get(DATE)
        .and_then(|v| v.first())
        .cloned()
        .unwrap_or_default();
    t.bpm = parse_bpm(f.get(BPM).and_then(|v| v.first()).map(String::as_str));
    t.key = f
        .get(INITIAL_KEY)
        .map(|v| crate::library::musickey::canonical(&fields::join(v)))
        .unwrap_or_default();
    t.track_no = number(TRACK);
    t.track_total = number(TRACKS);
    t.disc_no = number(DISC);
    t.disc_total = number(DISCS);
}

fn apply_extras(t: &mut TrackInfo, x: &Extras) {
    t.rg_track_gain = parse_gain(x.track_gain.as_deref());
    t.rg_track_peak = parse_peak(x.track_peak.as_deref());
    t.rg_album_gain = parse_gain(x.album_gain.as_deref());
    t.rg_album_peak = parse_peak(x.album_peak.as_deref());
    t.has_art |= x.art;
    t.has_lyrics = x.lyrics;
}

/// DSD: native rate, 1 bit, tags from the embedded ID3v2.
fn read_dsd(t: &mut TrackInfo, path: &Path) {
    t.codec = "DSD".into();
    t.lossless = true;
    let Ok(d) = super::dsd::read(path) else {
        return;
    };
    let rate = u64::from(d.info.dsd_rate.max(1));
    t.samplerate = d.info.dsd_rate;
    t.channels = d.info.channels;
    t.bits = 1;
    t.duration_ms = d.info.samples_per_channel * 1000 / rate;
    t.bitrate = u32::try_from(rate * u64::from(d.info.channels) / 1000).unwrap_or(u32::MAX);
    if let Some(tag) = d.tag {
        let tag = native::Native::Id3v2(tag);
        apply_fields(t, &tag.fields());
        apply_extras(t, &tag.extras());
    }
}

fn modified_secs(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Reads a file's tags and properties. Fails only when the file cannot be accessed
/// (the reason in the interface language, §18);
/// files lofty does not understand keep their path, size and codec guess.
pub fn read(path: &Path) -> Result<TrackInfo, String> {
    let meta = std::fs::metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => crate::t!("error.file_not_found").to_string(),
        std::io::ErrorKind::PermissionDenied => crate::t!("player.access_denied").to_string(),
        _ => crate::t!("player.read_error").to_string(),
    })?;
    if meta.is_dir() {
        return Err(crate::t!("player.is_folder").into());
    }
    let mut t = TrackInfo {
        path: path.to_string_lossy().into_owned(),
        size: meta.len(),
        mtime: modified_secs(&meta),
        ..TrackInfo::default()
    };
    if super::dsd::is_dsd(path) {
        read_dsd(&mut t, path);
        return Ok(t);
    }
    if let Ok(f) = native::load(path, true) {
        let p = &f.props;
        t.duration_ms = p.duration().as_millis() as u64;
        t.bitrate = p
            .audio_bitrate()
            .or_else(|| p.overall_bitrate())
            .unwrap_or(0);
        t.samplerate = p.sample_rate().unwrap_or(0);
        t.channels = p.channels().map(u16::from).unwrap_or(0);
        let bits = p.bit_depth().map(u16::from).unwrap_or(0);
        let (codec, mut lossless) = codec_of(&f.file_type, bits);
        match f.file_type {
            // lofty reports the encoder's input rate; Opus always decodes at 48 kHz.
            FileType::Opus => t.samplerate = 48_000,
            // Hybrid WavPack is lossy unless its `.wvc` correction file is there.
            FileType::WavPack => lossless = wavpack_lossless(path),
            _ => {}
        }
        t.codec = codec;
        t.lossless = lossless;
        t.bits = if lossless { bits } else { 0 };
        t.has_art = f.block_pictures;
        apply_fields(&mut t, &f.shown().0);
        apply_extras(&mut t, &f.extras());
    }
    Ok(t)
}

/// Expands files and folders (recursively, sorted by name) into audio files. In each
/// folder the CUE sheets that take over images ([`super::cue::folder_claims`]) are
/// listed instead of those images; other sheets there are left out. A sheet given
/// explicitly hides the images it describes from the result as well.
pub fn expand(paths: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for p in paths {
        if p.is_dir() {
            let mut stack = vec![p.clone()];
            let mut found = Vec::new();
            while let Some(dir) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&dir) else {
                    continue;
                };
                let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
                entries.sort_by_key(|e| e.to_string_lossy().to_lowercase());
                let mut files = Vec::new();
                for e in entries.into_iter().rev() {
                    if e.is_dir() {
                        stack.push(e);
                    } else if is_audio(&e) {
                        files.push(e);
                    }
                }
                found.extend(with_sheets(files));
            }
            found.sort_by_key(|e| e.to_string_lossy().to_lowercase());
            out.extend(found);
        } else {
            out.push(p.clone());
        }
    }
    super::cue::hide_described(&mut out, paths);
    out
}

/// The audio files of one folder with its CUE sheets applied: a sheet that takes over
/// images replaces them, other sheets are dropped.
fn with_sheets(files: Vec<std::path::PathBuf>) -> Vec<std::path::PathBuf> {
    let (sheets, audio): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| super::cue::is_cue(f));
    if sheets.is_empty() {
        return audio;
    }
    let claims = super::cue::folder_claims(&sheets, &audio);
    let taken = |f: &std::path::PathBuf| claims.iter().any(|c| c.images.contains(f));
    let mut out: Vec<_> = audio.iter().filter(|f| !taken(f)).cloned().collect();
    out.extend(claims.into_iter().map(|c| c.sheet));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::fixtures::{sweep, write_wav, Pcm};

    #[test]
    fn reads_wav_properties_and_expands_folders() {
        let dir = std::env::temp_dir().join(format!("lorem-tags-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).expect("dir");
        let a = dir.join("b.wav");
        let b = dir.join("sub").join("a.wav");
        write_wav(&a, 44100, 2, Pcm::I16, &sweep(44100, 2, 44100, 0.5)).expect("wav");
        write_wav(&b, 48000, 1, Pcm::I24, &sweep(48000, 1, 24000, 0.5)).expect("wav");
        std::fs::write(dir.join("notes.txt"), "x").expect("txt");
        let t = read(&a).expect("read");
        assert_eq!(t.codec, "PCM");
        assert!(t.lossless);
        assert_eq!((t.samplerate, t.channels, t.bits), (44100, 2, 16));
        assert_eq!(t.duration_ms, 1000);
        assert_eq!(t.bitrate, 1411);
        let t = read(&b).expect("read");
        assert_eq!(
            (t.samplerate, t.channels, t.bits, t.duration_ms),
            (48000, 1, 24, 500)
        );
        assert_eq!(
            read(&dir.join("missing.flac")).err().as_deref(),
            Some("file not found")
        );
        let files = expand(std::slice::from_ref(&dir));
        assert_eq!(files, vec![a, b]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replaygain_values_parse() {
        assert_eq!(parse_gain(Some("-6.53 dB")), Some(-6.53));
        assert_eq!(parse_gain(Some("+1.20 dB")), Some(1.2));
        assert_eq!(parse_gain(Some("x")), None);
        assert_eq!(parse_peak(Some("0.988123")), Some(0.988123));
        assert_eq!(parse_bpm(Some("128")), Some(128.0));
        assert_eq!(parse_bpm(Some(" 127,46 BPM")), Some(127.5));
        assert_eq!(parse_bpm(Some("0")), None);
        assert_eq!(parse_bpm(Some("fast")), None);
    }
}

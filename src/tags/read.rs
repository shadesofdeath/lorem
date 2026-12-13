//! Reading tags and stream properties into a [`TrackInfo`] (lofty). Writing and the
//! full field set arrive with the tag editor (§11).

use crate::library::track::TrackInfo;
use lofty::file::FileType;
use lofty::prelude::*;
use lofty::tag::Tag;
use std::path::Path;

/// File types added to playlists (§9). Formats whose decoder arrives later still get
/// listed; playing them reports `Cannot play: … (unsupported format)` until then.
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "flac", "mp3", "m4a", "m4b", "mp4", "aac", "ogg", "oga", "opus", "wav", "wave", "aif", "aiff",
    "aifc", "wv", "ape", "dsf", "dff",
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

fn text(v: Option<std::borrow::Cow<'_, str>>) -> String {
    v.map(|s| s.trim().to_string()).unwrap_or_default()
}

fn apply_tag(t: &mut TrackInfo, tag: &Tag) {
    t.title = text(tag.title());
    t.artist = text(tag.artist());
    t.album = text(tag.album());
    t.genre = text(tag.genre());
    t.comment = text(tag.comment());
    t.album_artist = tag
        .get_string(&ItemKey::AlbumArtist)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    t.date = tag
        .get_string(&ItemKey::RecordingDate)
        .or_else(|| tag.get_string(&ItemKey::Year))
        .map(|s| s.trim().to_string())
        .or_else(|| tag.year().map(|y| y.to_string()))
        .unwrap_or_default();
    t.track_no = tag.track().unwrap_or(0);
    t.track_total = tag.track_total().unwrap_or(0);
    t.disc_no = tag.disk().unwrap_or(0);
    t.disc_total = tag.disk_total().unwrap_or(0);
    t.rg_track_gain = parse_gain(tag.get_string(&ItemKey::ReplayGainTrackGain));
    t.rg_track_peak = parse_peak(tag.get_string(&ItemKey::ReplayGainTrackPeak));
    t.rg_album_gain = parse_gain(tag.get_string(&ItemKey::ReplayGainAlbumGain));
    t.rg_album_peak = parse_peak(tag.get_string(&ItemKey::ReplayGainAlbumPeak));
    t.has_art = !tag.pictures().is_empty();
    t.has_lyrics = tag
        .get_string(&ItemKey::Lyrics)
        .is_some_and(|s| !s.trim().is_empty());
}

fn modified_secs(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Reads a file's tags and properties. Fails only when the file cannot be accessed;
/// files lofty does not understand keep their path, size and codec guess.
pub fn read(path: &Path) -> Result<TrackInfo, String> {
    let meta = std::fs::metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "file not found".to_string(),
        std::io::ErrorKind::PermissionDenied => "access denied".to_string(),
        _ => "read error".to_string(),
    })?;
    if meta.is_dir() {
        return Err("is a folder".into());
    }
    let mut t = TrackInfo {
        path: path.to_string_lossy().into_owned(),
        size: meta.len(),
        mtime: modified_secs(&meta),
        ..TrackInfo::default()
    };
    let probed = lofty::probe::Probe::open(path).and_then(|p| match p.guess_file_type() {
        Ok(p) => p.read(),
        Err(e) => Err(e.into()),
    });
    match probed {
        Ok(f) => {
            let p = f.properties();
            t.duration_ms = p.duration().as_millis() as u64;
            t.bitrate = p
                .audio_bitrate()
                .or_else(|| p.overall_bitrate())
                .unwrap_or(0);
            t.samplerate = p.sample_rate().unwrap_or(0);
            t.channels = p.channels().map(u16::from).unwrap_or(0);
            let bits = p.bit_depth().map(u16::from).unwrap_or(0);
            let (codec, lossless) = codec_of(&f.file_type(), bits);
            t.codec = codec;
            t.lossless = lossless;
            t.bits = if lossless { bits } else { 0 };
            if let Some(tag) = f.primary_tag().or_else(|| f.first_tag()) {
                apply_tag(&mut t, tag);
            }
        }
        Err(_) => {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if ext == "dsf" || ext == "dff" {
                t.codec = "DSD".into();
                t.lossless = true;
            }
        }
    }
    Ok(t)
}

/// Expands files and folders (recursively, sorted by name) into audio files.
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
                for e in entries.into_iter().rev() {
                    if e.is_dir() {
                        stack.push(e);
                    } else if is_audio(&e) {
                        found.push(e);
                    }
                }
            }
            found.sort_by_key(|e| e.to_string_lossy().to_lowercase());
            out.extend(found);
        } else {
            out.push(p.clone());
        }
    }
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
    }
}

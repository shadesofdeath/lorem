//! The converter (Faz 21): library tracks → files in another format, with their
//! tags, cover, lyrics and ReplayGain values.
//!
//! [`Codec`] and its quality value are what the user picks; [`plan`] turns tracks
//! into [`Job`]s (destination paths from a template, unique within the batch);
//! [`convert`] runs one job: it decodes the track (a CUE track only its region),
//! encodes into a temporary file next to the destination, writes the tags and
//! renames the file into place, so a failed or cancelled conversion never leaves
//! a partial file under the final name.

use super::flac::FlacEncoder;
use super::opus::OpusFileEncoder;
use super::system::{
    ApeFileEncoder, ApeOptions, MfFileEncoder, MfOptions, WavPackFileEncoder, WavPackOptions,
};
use super::wav::{WavFormat, WavWriter};
use super::{Encoder, PcmSpec, TranscodeError};
use crate::audio::decoder::{self, Spec};
use crate::library::naming;
use crate::library::track::TrackInfo;
use crate::playlist::titleformat::{FieldSource, Format};
use crate::sys::mf::EncodeFormat;
use crate::sys::{ape, wavpack::Compression};
use crate::tags::write::Edit;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Frames decoded and encoded per step.
const BLOCK: usize = 8192;

/// Output formats, lossless first (the order of the format rows).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Codec {
    Flac,
    Wav,
    Alac,
    WavPack,
    Ape,
    Opus,
    Aac,
    HeAac,
    Mp3,
    Wma,
}

impl Codec {
    pub const ALL: [Codec; 10] = [
        Codec::Flac,
        Codec::Wav,
        Codec::Alac,
        Codec::WavPack,
        Codec::Ape,
        Codec::Opus,
        Codec::Aac,
        Codec::HeAac,
        Codec::Mp3,
        Codec::Wma,
    ];

    /// The lossless formats (first row), then the lossy ones (second row).
    pub const LOSSLESS: [Codec; 5] = [
        Codec::Flac,
        Codec::Wav,
        Codec::Alac,
        Codec::WavPack,
        Codec::Ape,
    ];
    pub const LOSSY: [Codec; 5] = [
        Codec::Opus,
        Codec::Aac,
        Codec::HeAac,
        Codec::Mp3,
        Codec::Wma,
    ];

    /// The key in `state.toml`.
    pub fn key(self) -> &'static str {
        match self {
            Codec::Flac => "flac",
            Codec::Wav => "wav",
            Codec::Alac => "alac",
            Codec::WavPack => "wavpack",
            Codec::Ape => "ape",
            Codec::Opus => "opus",
            Codec::Aac => "aac",
            Codec::HeAac => "he_aac",
            Codec::Mp3 => "mp3",
            Codec::Wma => "wma",
        }
    }

    pub fn parse(s: &str) -> Option<Codec> {
        let s = s.trim().to_ascii_lowercase().replace('-', "_");
        Codec::ALL.into_iter().find(|c| c.key() == s)
    }

    /// The name shown on its button (format names are not translated).
    pub fn name(self) -> &'static str {
        match self {
            Codec::Flac => "FLAC",
            Codec::Wav => "WAV",
            Codec::Alac => "ALAC",
            Codec::WavPack => "WavPack",
            Codec::Ape => "APE",
            Codec::Opus => "Opus",
            Codec::Aac => "AAC",
            Codec::HeAac => "HE-AAC",
            Codec::Mp3 => "MP3",
            Codec::Wma => "WMA",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Codec::Flac => "flac",
            Codec::Wav => "wav",
            Codec::Alac | Codec::Aac | Codec::HeAac => "m4a",
            Codec::WavPack => "wv",
            Codec::Ape => "ape",
            Codec::Opus => "opus",
            Codec::Mp3 => "mp3",
            Codec::Wma => "wma",
        }
    }

    pub fn lossless(self) -> bool {
        Codec::LOSSLESS.contains(&self)
    }

    /// Whether lyrics can be embedded in its tags (not in the APE tags of WavPack
    /// and Monkey's Audio, see `lyrics::embedded`; WMA takes no tags at all).
    pub fn embeds_lyrics(self) -> bool {
        !matches!(self, Codec::WavPack | Codec::Ape | Codec::Wma)
    }

    pub fn index(self) -> usize {
        Codec::ALL.iter().position(|c| *c == self).unwrap_or(0)
    }

    /// The quality choices of this format, as stored: FLAC compression levels;
    /// WAV / ALAC bit depths (0 = like the source, 32 = WAV float); WavPack and
    /// Monkey's Audio compression steps (0 = fastest); lossy bitrates in kbps.
    pub fn qualities(self) -> &'static [u32] {
        match self {
            Codec::Flac => &[0, 1, 2, 3, 4, 5, 6, 7, 8],
            Codec::Wav => &[0, 16, 24, 32],
            Codec::Alac => &[0, 16, 24],
            Codec::WavPack => &[0, 1, 2, 3],
            Codec::Ape => &[0, 1, 2, 3, 4],
            Codec::Opus => &[64, 96, 128, 160, 192, 256],
            Codec::Aac => &[128, 160, 192, 256, 320],
            Codec::HeAac => &[32, 48, 64],
            Codec::Mp3 => &[128, 160, 192, 256, 320],
            Codec::Wma => &[128, 160, 192, 256, 320],
        }
    }

    pub fn default_quality(self) -> u32 {
        match self {
            Codec::Flac => 5,
            Codec::Wav | Codec::Alac => 0,
            Codec::WavPack | Codec::Ape => 1,
            Codec::Opus => 160,
            Codec::Aac => 256,
            Codec::HeAac => 64,
            Codec::Mp3 => 320,
            Codec::Wma => 192,
        }
    }

    /// `q` when it is one of [`Codec::qualities`], else the default.
    pub fn valid_quality(self, q: u32) -> u32 {
        if self.qualities().contains(&q) {
            q
        } else {
            self.default_quality()
        }
    }

    /// Whether the system can encode it (Media Foundation formats may be missing,
    /// e.g. on N editions of Windows). May take a moment on the first call.
    pub fn available(self) -> bool {
        match self.mf_format() {
            Some(f) => crate::sys::mf::encoder_available(f),
            None => true,
        }
    }

    fn mf_format(self) -> Option<EncodeFormat> {
        match self {
            Codec::Alac => Some(EncodeFormat::Alac),
            Codec::Aac => Some(EncodeFormat::Aac),
            Codec::HeAac => Some(EncodeFormat::HeAac),
            Codec::Mp3 => Some(EncodeFormat::Mp3),
            Codec::Wma => Some(EncodeFormat::Wma),
            _ => None,
        }
    }
}

/// What to do when a destination file already exists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Existing {
    #[default]
    Skip,
    Overwrite,
    /// Write `name (2).ext` beside it.
    KeepBoth,
}

impl Existing {
    pub const ALL: [Existing; 3] = [Existing::Skip, Existing::Overwrite, Existing::KeepBoth];

    pub fn key(self) -> &'static str {
        match self {
            Existing::Skip => "skip",
            Existing::Overwrite => "overwrite",
            Existing::KeepBoth => "keep_both",
        }
    }

    pub fn parse(s: &str) -> Option<Existing> {
        let s = s.trim().to_ascii_lowercase().replace('-', "_");
        Existing::ALL.into_iter().find(|e| e.key() == s)
    }
}

/// Everything the converter window remembers (kept in `state.toml` `[converter]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub codec: Codec,
    /// The quality of every format, by [`Codec::index`] (switching formats keeps
    /// each one's choice).
    pub quality: [u32; 10],
    /// Output folder; empty until one is chosen.
    pub folder: String,
    pub template: String,
    pub existing: Existing,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            codec: Codec::Flac,
            quality: Codec::ALL.map(Codec::default_quality),
            folder: String::new(),
            template: naming::DEFAULT_TEMPLATE.to_string(),
            existing: Existing::Skip,
        }
    }
}

impl Settings {
    /// The quality of the chosen format.
    pub fn quality(&self) -> u32 {
        let c = self.codec;
        c.valid_quality(self.quality.get(c.index()).copied().unwrap_or(0))
    }

    pub fn set_quality(&mut self, q: u32) {
        let c = self.codec;
        if let Some(slot) = self.quality.get_mut(c.index()) {
            *slot = c.valid_quality(q);
        }
    }

    /// Out-of-range qualities replaced by defaults, an empty template by the default.
    pub fn sanitized(mut self) -> Settings {
        for c in Codec::ALL {
            if let Some(slot) = self.quality.get_mut(c.index()) {
                *slot = c.valid_quality(*slot);
            }
        }
        if self.template.trim().is_empty() {
            self.template = naming::DEFAULT_TEMPLATE.to_string();
        }
        self
    }
}

/// A track's fields for templates.
struct Fields<'a>(&'a TrackInfo);

impl FieldSource for Fields<'_> {
    fn field(&self, name: &str) -> Option<String> {
        self.0.field(name)
    }
}

/// The path `template` gives for `track` (with the format's extension), relative
/// to the output folder: for the window's preview line.
pub fn relative_dest(template: &str, track: &TrackInfo, codec: Codec) -> Option<PathBuf> {
    naming::relative_path(&Format::parse(template), &Fields(track), codec.extension())
}

/// One file to write.
#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub track: TrackInfo,
    /// The planned destination (unique within the batch).
    pub dest: PathBuf,
}

/// Why a track was not converted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Cancelled,
    /// The template gives no file name for this track.
    NoName,
    /// The destination is the source file itself.
    SameFile,
    /// The source cannot be read or decoded (reason from the decoder).
    Source(String),
    /// The format cannot take this audio, or the encoder failed.
    Encoder(String),
    /// Creating the folder or the file, or moving it into place, failed.
    Write(String),
}

/// What happened to a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Written; `warning` when the audio is there but the tags could not be written.
    Converted {
        path: PathBuf,
        warning: Option<String>,
    },
    /// The destination existed and was left as it was.
    Skipped(PathBuf),
}

/// Jobs for `tracks` (in order): the destination of each is `folder` joined with the
/// path `template` gives, with the format's extension. Tracks for which the
/// template gives nothing are returned in the second list (by index). Destinations
/// are unique within the batch (`name (2).ext`, …); with [`Existing::KeepBoth`] also
/// against files already on disk.
pub fn plan(
    tracks: &[TrackInfo],
    folder: &Path,
    template: &str,
    codec: Codec,
    existing: Existing,
) -> (Vec<Job>, Vec<usize>) {
    let format = Format::parse(template);
    let mut taken: HashSet<String> = HashSet::new();
    let mut jobs = Vec::new();
    let mut unnamed = Vec::new();
    for (i, t) in tracks.iter().enumerate() {
        let Some(rel) = naming::relative_path(&format, &Fields(t), codec.extension()) else {
            unnamed.push(i);
            continue;
        };
        let wanted = folder.join(rel);
        let dest = naming::unique(&wanted, |p| {
            taken.contains(&naming::path_key(p)) || (existing == Existing::KeepBoth && p.exists())
        });
        taken.insert(naming::path_key(&dest));
        jobs.push(Job {
            track: t.clone(),
            dest,
        });
    }
    (jobs, unnamed)
}

/// The temporary file a job writes before it is renamed to `dest`: same folder and
/// extension (Media Foundation picks the container from it), `.converting` before it.
pub fn temp_path(dest: &Path) -> PathBuf {
    let stem = dest
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    match dest.extension() {
        Some(ext) => dest.with_file_name(format!("{stem}.converting.{}", ext.to_string_lossy())),
        None => dest.with_file_name(format!("{stem}.converting")),
    }
}

/// Depth the source holds, for choosing the stored depth: 0 (lossy) and DSD count
/// as 24-bit material for lossless outputs, which must not throw resolution away.
fn source_bits(spec: &Spec) -> u16 {
    match spec.bits {
        0 => 0,
        b => b.min(32),
    }
}

/// The encoder of `codec` at quality `q` writing `path` for audio of `spec`.
/// `max_frames` bounds the length when known (Monkey's Audio sizes its seek table).
pub fn create_encoder(
    path: &Path,
    codec: Codec,
    q: u32,
    spec: &Spec,
    max_frames: Option<u64>,
) -> Result<Box<dyn Encoder>, TranscodeError> {
    let pcm = PcmSpec {
        rate: spec.rate,
        channels: spec.channels,
        mask: spec.mask,
    };
    let src = source_bits(spec);
    let q = codec.valid_quality(q);
    // Lossless depth: the source's, 16-bit for lossy sources.
    let depth = |choice: u32| -> u16 {
        match choice {
            16 => 16,
            24 => 24,
            32 => 32,
            _ if src == 0 => 16,
            _ => src,
        }
    };
    // Dither whenever the stored depth is below what the decoded audio holds.
    let dither = |stored: u16| src == 0 || src > stored;
    Ok(match codec {
        Codec::Flac => {
            let bits = if src > 16 { 24 } else { 16 };
            Box::new(FlacEncoder::create(path, pcm, bits, q as u8, dither(bits))?)
        }
        Codec::Wav => {
            let format = match depth(q) {
                0..=16 => WavFormat::Pcm16,
                17..=24 => WavFormat::Pcm24,
                _ if q == 32 => WavFormat::Float32,
                _ => WavFormat::Pcm32,
            };
            Box::new(WavWriter::create(path, pcm, format, dither(format.bits()))?)
        }
        Codec::Alac => {
            let bits = depth(q).clamp(16, 32);
            let opts = MfOptions {
                format: EncodeFormat::Alac,
                kbps: 0,
                bits,
                dither: dither(bits),
            };
            Box::new(MfFileEncoder::create(path, &pcm, &opts)?)
        }
        Codec::WavPack => {
            let bits = depth(0).clamp(8, 32);
            let compression = match q {
                0 => Compression::Fast,
                2 => Compression::High,
                3 => Compression::VeryHigh,
                _ => Compression::Normal,
            };
            let opts = WavPackOptions {
                bits,
                compression,
                dither: dither(bits),
                ..WavPackOptions::default()
            };
            Box::new(WavPackFileEncoder::create(path, &pcm, &opts)?)
        }
        Codec::Ape => {
            let bits = match depth(0) {
                0..=8 => 8,
                9..=16 => 16,
                17..=24 => 24,
                _ => 32,
            };
            let level = ape::LEVELS
                .get(q as usize)
                .copied()
                .unwrap_or(ape::LEVEL_NORMAL);
            let opts = ApeOptions {
                bits,
                float: false,
                level,
                dither: dither(bits),
                max_frames,
            };
            Box::new(ApeFileEncoder::create(path, &pcm, &opts)?)
        }
        Codec::Opus => {
            // The bitrate is for stereo: mono takes half, more channels more.
            let kbps = match spec.channels {
                1 => (q / 2).max(32),
                2 => q,
                n => q * u32::from(n) / 2,
            };
            Box::new(OpusFileEncoder::create(path, pcm, kbps, 10)?)
        }
        Codec::Aac | Codec::HeAac | Codec::Mp3 | Codec::Wma => {
            let format = codec.mf_format().unwrap_or(EncodeFormat::Aac);
            let opts = MfOptions {
                format,
                kbps: q,
                bits: 16,
                dither: dither(16),
            };
            Box::new(MfFileEncoder::create(path, &pcm, &opts)?)
        }
    })
}

/// The track plays a region of its file (a CUE track).
fn is_region(t: &TrackInfo) -> bool {
    t.subsong > 0 || t.start_ms > 0 || t.end_ms.is_some()
}

/// Digits-only values of number fields (anything else would make the tag write fail).
fn number_ok(values: &[String]) -> bool {
    matches!(values, [v] if (1..=9).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit()))
}

/// The tag edits that give the converted file the source's tags: every field of a
/// whole file (a CUE track: the track's own values), its cover (embedded, else the
/// folder's), its embedded lyrics and its ReplayGain values.
pub fn tag_edits(track: &TrackInfo) -> Vec<Edit> {
    let path = Path::new(&track.path);
    let mut edits = Vec::new();
    let set = |edits: &mut Vec<Edit>, name: &str, value: String| {
        if !value.trim().is_empty() {
            edits.push(Edit::Set {
                name: name.to_string(),
                values: vec![value],
            });
        }
    };
    let whole = !is_region(track);
    let fields = if whole {
        crate::tags::fields::read_fields(path).ok()
    } else {
        None
    };
    match fields {
        Some(f) => {
            for field in f.fields {
                if field.values.iter().all(|v| v.trim().is_empty()) {
                    continue;
                }
                let is_number = crate::tags::fields::canonical_name(&field.name)
                    .is_some_and(|n| crate::tags::fields::is_number(&n));
                if is_number && !number_ok(&field.values) {
                    continue;
                }
                edits.push(Edit::Set {
                    name: field.name,
                    values: field.values,
                });
            }
        }
        None => {
            let num = |n: u32| if n > 0 { n.to_string() } else { String::new() };
            set(&mut edits, "Artist", track.artist.clone());
            set(&mut edits, "Title", track.title.clone());
            set(&mut edits, "Album", track.album.clone());
            set(&mut edits, "Album artist", track.album_artist.clone());
            set(&mut edits, "Date", track.date.clone());
            set(&mut edits, "Genre", track.genre.clone());
            set(&mut edits, "Comment", track.comment.clone());
            set(&mut edits, "Track number", num(track.track_no));
            set(&mut edits, "Total tracks", num(track.track_total));
            set(&mut edits, "Disc number", num(track.disc_no));
            set(&mut edits, "Total discs", num(track.disc_total));
        }
    }
    if let Some((data, _)) = crate::art::local::find_local(path, &track.album, false) {
        if crate::art::musicbrainz::sniff_image(&data).is_some() {
            edits.push(Edit::Cover { data });
        }
    }
    if whole {
        if let Some(l) = crate::lyrics::embedded::read(path) {
            if !l.text.trim().is_empty() {
                edits.push(Edit::Lyrics { text: l.text });
            }
        }
    }
    let pair = |gain: Option<f32>, peak: Option<f32>| {
        gain.map(|g| (format!("{g:.2} dB"), format!("{:.6}", peak.unwrap_or(1.0))))
    };
    let track_rg = pair(track.rg_track_gain, track.rg_track_peak);
    let album_rg = pair(track.rg_album_gain, track.rg_album_peak);
    if track_rg.is_some() || album_rg.is_some() {
        edits.push(Edit::ReplayGain {
            track: track_rg,
            album: album_rg,
        });
    }
    edits
}

/// The same file (paths compared after resolving, case-insensitively when either
/// cannot be resolved).
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => naming::path_key(a) == naming::path_key(b),
    }
}

/// Removes the partial temporary file (and a WavPack correction file beside it).
fn discard(temp: &Path) {
    let _ = std::fs::remove_file(temp);
}

/// Converts one job to `codec` at quality `q`. `progress` gets the done fraction
/// (0–1) after every block; `cancel` is polled as often.
pub fn convert(
    job: &Job,
    codec: Codec,
    q: u32,
    existing: Existing,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<Outcome, Failure> {
    let src = Path::new(&job.track.path);
    let mut dest = job.dest.clone();
    if same_file(src, &dest) {
        return Err(Failure::SameFile);
    }
    if dest.exists() {
        match existing {
            Existing::Skip => return Ok(Outcome::Skipped(dest)),
            Existing::Overwrite => {}
            Existing::KeepBoth => dest = naming::unique(&dest, |p| p.exists()),
        }
    }
    let mut dec = decoder::open(src).map_err(|e| Failure::Source(e.0))?;
    let spec = dec.spec().clone();
    let channels = usize::from(spec.channels.max(1));
    let rate = u64::from(spec.rate.max(1));
    let t = &job.track;
    let start = if t.start_ms > 0 {
        dec.seek(t.start_ms).map_err(|e| Failure::Source(e.0))?
    } else {
        0
    };
    let end = t
        .end_ms
        .map(|e| e * rate / 1000)
        .or(dec.frames())
        .filter(|e| *e > start);
    let total = end.map(|e| e - start);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| Failure::Write(e.to_string()))?;
    }
    let temp = temp_path(&dest);
    discard(&temp);
    let mut enc = match create_encoder(&temp, codec, q, &spec, total) {
        Ok(e) => e,
        Err(e) => {
            discard(&temp);
            return Err(match e {
                TranscodeError::Io(e) => Failure::Write(e.to_string()),
                other => Failure::Encoder(other.to_string()),
            });
        }
    };
    let mut buf = vec![0.0f32; BLOCK * channels];
    let mut frame = start;
    let mut written: u64 = 0;
    let failed = |enc: Box<dyn Encoder>, f: Failure| {
        drop(enc);
        discard(&temp);
        Err(f)
    };
    loop {
        if cancel.load(Ordering::Relaxed) {
            return failed(enc, Failure::Cancelled);
        }
        let mut want = BLOCK;
        if let Some(end) = end.filter(|_| t.end_ms.is_some()) {
            let left = end.saturating_sub(frame);
            if left == 0 {
                break;
            }
            want = want.min(left as usize);
        }
        let n = match dec.read(&mut buf[..want * channels]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => return failed(enc, Failure::Source(e.0)),
        };
        if let Err(e) = enc.write(&buf[..n * channels]) {
            return failed(enc, Failure::Encoder(e.to_string()));
        }
        frame += n as u64;
        written += n as u64;
        if let Some(total) = total {
            progress((written as f64 / total.max(1) as f64).min(1.0) as f32);
        }
    }
    if written == 0 {
        return failed(enc, Failure::Source("no audio".into()));
    }
    if let Err(e) = enc.finish() {
        discard(&temp);
        return Err(match e {
            TranscodeError::Io(e) => Failure::Write(e.to_string()),
            other => Failure::Encoder(other.to_string()),
        });
    }
    if cancel.load(Ordering::Relaxed) {
        discard(&temp);
        return Err(Failure::Cancelled);
    }
    let mut edits = tag_edits(t);
    if !codec.embeds_lyrics() {
        edits.retain(|e| !matches!(e, Edit::Lyrics { .. }));
    }
    let warning = if edits.is_empty() || !crate::tags::write::is_writable(&temp) {
        None
    } else {
        crate::tags::write::write(&temp, &edits).err()
    };
    if let Err(e) = std::fs::rename(&temp, &dest) {
        discard(&temp);
        return Err(Failure::Write(e.to_string()));
    }
    progress(1.0);
    Ok(Outcome::Converted {
        path: dest,
        warning,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(title: &str, album: &str, no: u32) -> TrackInfo {
        TrackInfo {
            path: format!(r"C:\Music\{album}\{no:02} {title}.flac"),
            title: title.into(),
            artist: "Northern Static".into(),
            album: album.into(),
            track_no: no,
            ..TrackInfo::default()
        }
    }

    #[test]
    fn codecs_have_keys_extensions_and_qualities() {
        for c in Codec::ALL {
            assert_eq!(Codec::parse(c.key()), Some(c));
            assert!(c.qualities().contains(&c.default_quality()), "{c:?}");
            assert_eq!(Codec::ALL[c.index()], c);
            assert_eq!(c.lossless(), Codec::LOSSLESS.contains(&c));
            assert!(!c.extension().is_empty());
        }
        assert_eq!(Codec::parse("HE-AAC"), Some(Codec::HeAac));
        assert_eq!(Codec::parse("ogg"), None);
        assert_eq!(Codec::Alac.extension(), "m4a");
        assert_eq!(Codec::Flac.valid_quality(12), 5);
        for e in Existing::ALL {
            assert_eq!(Existing::parse(e.key()), Some(e));
        }
    }

    #[test]
    fn settings_keep_a_quality_per_format() {
        let mut s = Settings::default();
        assert_eq!(s.quality(), 5);
        s.set_quality(8);
        s.codec = Codec::Mp3;
        assert_eq!(s.quality(), 320);
        s.set_quality(192);
        s.set_quality(7); // not an MP3 bitrate: the default
        assert_eq!(s.quality(), 320);
        s.codec = Codec::Flac;
        assert_eq!(s.quality(), 8);
        let mut bad = Settings::default();
        bad.quality[Codec::Opus.index()] = 5;
        bad.template = "  ".into();
        let ok = bad.sanitized();
        assert_eq!(ok.quality[Codec::Opus.index()], 160);
        assert_eq!(ok.template, naming::DEFAULT_TEMPLATE);
    }

    #[test]
    fn plans_are_unique_within_the_batch() {
        let tracks = vec![
            track("Harbour Lights", "Low Tide Radio", 1),
            track("Harbour Lights", "Low Tide Radio", 1),
            TrackInfo::default(),
            track("Static Bloom", "Low Tide Radio", 2),
        ];
        let out = Path::new(r"Z:\no-such-folder\out");
        let (jobs, unnamed) = plan(&tracks, out, "%album%\\%title%", Codec::Mp3, Existing::Skip);
        assert_eq!(unnamed, vec![2]);
        let dests: Vec<String> = jobs
            .iter()
            .map(|j| j.dest.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            dests,
            [
                r"Z:\no-such-folder\out\Low Tide Radio\Harbour Lights.mp3",
                r"Z:\no-such-folder\out\Low Tide Radio\Harbour Lights (2).mp3",
                r"Z:\no-such-folder\out\Low Tide Radio\Static Bloom.mp3",
            ]
        );
        // The default template numbers the files.
        let (jobs, _) = plan(
            &tracks[..1],
            out,
            naming::DEFAULT_TEMPLATE,
            Codec::Flac,
            Existing::Skip,
        );
        assert_eq!(
            jobs[0].dest,
            out.join(r"Northern Static\Low Tide Radio\01 Harbour Lights.flac")
        );
    }

    #[test]
    fn temporary_files_keep_the_extension() {
        assert_eq!(
            temp_path(Path::new(r"C:\out\01 Song.m4a")),
            PathBuf::from(r"C:\out\01 Song.converting.m4a")
        );
        assert_eq!(
            temp_path(Path::new(r"C:\out\noext")),
            PathBuf::from(r"C:\out\noext.converting")
        );
    }

    #[test]
    fn region_tracks_take_their_own_values() {
        let t = TrackInfo {
            path: r"Z:\missing\image.flac".into(),
            subsong: 3,
            start_ms: 60_000,
            end_ms: Some(120_000),
            title: "Part Three".into(),
            artist: "Ilse Corva".into(),
            album: "Paper Satellites".into(),
            date: "2023".into(),
            track_no: 3,
            track_total: 9,
            rg_track_gain: Some(-6.5),
            rg_track_peak: Some(0.98),
            ..TrackInfo::default()
        };
        let edits = tag_edits(&t);
        let set = |name: &str| {
            edits.iter().find_map(|e| match e {
                Edit::Set { name: n, values } if n == name => Some(values.clone()),
                _ => None,
            })
        };
        assert_eq!(set("Title"), Some(vec!["Part Three".to_string()]));
        assert_eq!(set("Track number"), Some(vec!["3".to_string()]));
        assert_eq!(set("Total tracks"), Some(vec!["9".to_string()]));
        assert_eq!(set("Genre"), None, "empty values are left out");
        assert_eq!(set("Disc number"), None, "0 is no number");
        assert!(edits.contains(&Edit::ReplayGain {
            track: Some(("-6.50 dB".into(), "0.980000".into())),
            album: None,
        }));
        assert!(number_ok(&["12".into()]));
        assert!(!number_ok(&["3/12".into()]));
        assert!(!number_ok(&["1".into(), "2".into()]));
    }

    #[test]
    fn a_missing_source_fails_without_leaving_files() {
        let dir = std::env::temp_dir().join(format!("lorem-convert-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let job = Job {
            track: TrackInfo {
                path: dir.join("missing.flac").to_string_lossy().into_owned(),
                ..TrackInfo::default()
            },
            dest: dir.join("out").join("a.flac"),
        };
        let cancel = AtomicBool::new(false);
        let r = convert(&job, Codec::Flac, 5, Existing::Skip, &cancel, &mut |_| {});
        assert!(matches!(r, Err(Failure::Source(_))), "{r:?}");
        assert!(!dir.join("out").join("a.flac").exists());
        assert!(!temp_path(&dir.join("out").join("a.flac")).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

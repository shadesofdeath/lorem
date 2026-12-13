//! Decoder interface (README §8.1): `open(source) -> Box<dyn Decoder>`; `spec()`,
//! `duration()`, `seek(time)`, `read(&mut [f32]) -> frames`, interleaved `f32`.

pub mod aac;
pub mod ape;
pub mod dsd;
pub mod mf;
pub mod opus;
pub mod stream;
pub mod sym;
pub mod wavpack;

use std::fmt;
use std::io;
use std::path::Path;

/// Stream properties as decoded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spec {
    pub rate: u32,
    pub channels: u16,
    /// Speaker positions (`SPEAKER_*` / Symphonia `Channels` bits), 0 = unknown.
    pub mask: u32,
    /// Bits per sample of the source (0 for lossy codecs).
    pub bits: u16,
    /// Display name: `FLAC`, `MP3`, `AAC`, `ALAC`, `Vorbis`, `PCM`, …
    pub codec: String,
    /// Average bitrate in kbps (0 when unknown).
    pub bitrate_kbps: u32,
    pub lossless: bool,
}

/// Live metadata of an internet radio stream (README §14.1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamMeta {
    /// Station name (`icy-name`).
    pub name: Option<String>,
    /// Current title as sent (`StreamTitle`; Ogg streams: `Artist - Title` from the
    /// comments of the current link).
    pub title: Option<String>,
}

/// Short reason shown as `Cannot play: <file> (<reason>)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeError(pub String);

/// Reason of [`DecodeError::interrupted`].
const INTERRUPTED: &str = "interrupted";

impl DecodeError {
    pub fn new(reason: impl Into<String>) -> DecodeError {
        DecodeError(reason.into())
    }

    /// A stream gave up waiting for data because the engine has a newer command
    /// (play, stop, seek, output) or shuts down. Not a failure: never reported.
    pub fn interrupted() -> DecodeError {
        DecodeError::new(INTERRUPTED)
    }

    pub fn is_interrupted(&self) -> bool {
        self.0 == INTERRUPTED
    }

    pub fn from_io(e: &std::io::Error) -> DecodeError {
        DecodeError::new(match e.kind() {
            std::io::ErrorKind::NotFound => "file not found",
            std::io::ErrorKind::PermissionDenied => "access denied",
            std::io::ErrorKind::UnexpectedEof => "unexpected end of file",
            _ => "read error",
        })
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DecodeError {}

/// Payload of the I/O error a stream reader returns when it gives up waiting
/// ([`interrupt_error`]); decoders turn it into [`DecodeError::interrupted`].
#[derive(Debug)]
struct Interrupt;

impl fmt::Display for Interrupt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(INTERRUPTED)
    }
}

impl std::error::Error for Interrupt {}

pub(crate) fn interrupt_error() -> io::Error {
    io::Error::other(Interrupt)
}

pub(crate) fn is_interrupt(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<Interrupt>())
}

pub trait Decoder: Send {
    fn spec(&self) -> &Spec;

    /// Total length in frames, when known.
    fn frames(&self) -> Option<u64>;

    fn duration_ms(&self) -> Option<u64> {
        let rate = u64::from(self.spec().rate.max(1));
        self.frames().map(|f| f * 1000 / rate)
    }

    /// Seeks to `ms` from the start; returns the frame position reached (sample exact).
    fn seek(&mut self, ms: u64) -> Result<u64, DecodeError>;

    /// Reads up to `out.len() / channels` interleaved frames; `Ok(0)` = end of stream.
    fn read(&mut self, out: &mut [f32]) -> Result<usize, DecodeError>;

    /// Streams: station name and title when either changed since the last call (the
    /// first call after opening always answers). Files never report any.
    fn take_stream_meta(&mut self) -> Option<StreamMeta> {
        None
    }
}

/// Opens a local file with the first decoder that accepts it (README §9):
/// 1. DSF / DSDIFF (by content) → [`dsd::DsdDecoder`];
/// 2. Symphonia; AAC whose AudioSpecificConfig signals SBR / PS (HE-AAC) goes to Media
///    Foundation instead (Symphonia keeps it, core only, if Media Foundation fails);
/// 3. anything Symphonia cannot probe or decode → Media Foundation (`IMFSourceReader`,
///    PCM float). When that fails too, Symphonia's short reason is reported.
pub fn open(path: &Path) -> Result<Box<dyn Decoder>, DecodeError> {
    if let Some(d) = open_vendored(path) {
        return d;
    }
    if dsd::is_dsd_file(path) {
        return Ok(Box::new(dsd::DsdDecoder::open(path)?));
    }
    match sym::SymphoniaDecoder::open(path) {
        Ok(d) if d.is_he_aac() => match mf::MfDecoder::open(path) {
            Ok(m) => Ok(Box::new(m)),
            Err(_) => Ok(Box::new(d)),
        },
        Ok(d) => Ok(Box::new(d)),
        Err(e) if matches!(e.0.as_str(), "file not found" | "access denied") => Err(e),
        Err(e) => match mf::MfDecoder::open(path) {
            Ok(m) => Ok(Box::new(m)),
            Err(_) => Err(e),
        },
    }
}

/// Formats decoded by the vendored C libraries (README §9), chosen by extension; Ogg
/// files only when they carry Opus (Vorbis and FLAC in Ogg stay with Symphonia).
fn open_vendored(path: &Path) -> Option<Result<Box<dyn Decoder>, DecodeError>> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "opus" | "ogg" | "oga" if opus::is_opus(path) => Some(opus::open(path)),
        "wv" => Some(wavpack::open(path)),
        "ape" => Some(ape::open(path)),
        _ => None,
    }
}

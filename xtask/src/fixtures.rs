//! `gen-fixtures [--many N] [--out DIR]` (§9, §19): test audio files.
//!
//! * Without `--many`: WAV (16/24-bit, float) and AIFF (16/24-bit) signal files.
//!   The encoders for the other formats arrive with their decoders (Phase 11).
//! * Also without `--many`: Ogg Opus (stereo, 5.1), WavPack (16/24-bit, float, hybrid
//!   with and without `.wvc`) and APE (16/24-bit) files from the vendored encoders.
//! * `--many N`: N small real WAVs with `LIST`/`INFO` tags in an
//!   `Artist\Year - Album\NN Title.wav` tree, for library scan tests.
//! * CUE (WAV + .cue), always with the signal files: `cue-image.wav` (three tones)
//!   and `cue-image.cue` describing them as three tracks (README §9).
//! * `--flac-album`: the demo fixture's 46 tracks (Ek A: five albums) as tagged FLAC
//!   files with an embedded 1000×1000 front cover, in
//!   `Album artist\Year - Album\NN Title.flac` (README §19 T1: the sample playlist
//!   playing with its cover). The first track lasts 300 s (CPU measurements), the
//!   others 10 s; Media Foundation's FLAC encoder, else uncompressed FLAC frames.
//!   `playlist.m3u8` lists them in order.
//!
//! Default output: `%TEMP%\lorem-fixtures`, `%TEMP%\lorem-many` or `%TEMP%\lorem-flac46`.

use lorem::audio::fixtures::{flac_add_metadata, write_flac};
use lorem::audio::fixtures::{sweep, write_aiff, write_wav, write_wav_tagged, InfoTags, Pcm};
use lorem::audio::fixtures::{write_ape, write_opus, write_wavpack, OpusFixture, WavPackFixture};
use lorem::audio::fixtures_mf::{write_encoded, Encoded};
use std::path::{Path, PathBuf};

const FIRST: [&str; 10] = [
    "Northern", "Quiet", "Glass", "Paper", "Silver", "Hollow", "Velvet", "Amber", "Iron", "Lunar",
];
const SECOND: [&str; 10] = [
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
];
/// Artists with non-ASCII names (Turkish case folding in queries, §10.3).
const EXTRA: [&str; 4] = ["Ömer Işık", "İlkay Şahin", "Mara Velden", "Ilse Garve"];
const ADJ: [&str; 12] = [
    "Low", "Late", "Cold", "Distant", "Open", "Bright", "Slow", "Broken", "Golden", "Hidden",
    "Little", "Electric",
];
const NOUN: [&str; 12] = [
    "Radio", "Weather", "Fields", "Light", "Water", "Season", "Rooms", "Hours", "Maps", "Garden",
    "Signals", "Shores",
];
const GENRES: [&str; 8] = [
    "Indie Rock",
    "Jazz",
    "Ambient",
    "Electronic",
    "Folk",
    "Classical",
    "Hip Hop",
    "Pop",
];
const TRACKS_PER_ALBUM: usize = 10;
const ALBUMS_PER_ARTIST: usize = 5;

fn artist(i: usize) -> String {
    let n = FIRST.len() * SECOND.len();
    if i % 25 == 24 {
        return EXTRA[(i / 25) % EXTRA.len()].to_string();
    }
    let k = i % n;
    let base = format!("{} {}", FIRST[k / SECOND.len()], SECOND[k % SECOND.len()]);
    match i / n {
        0 => base,
        round => format!("{base} {}", round + 1),
    }
}

fn words(i: usize, salt: usize) -> String {
    let k = i.wrapping_mul(7).wrapping_add(salt.wrapping_mul(13));
    format!(
        "{} {}",
        ADJ[k % ADJ.len()],
        NOUN[(k / ADJ.len()) % NOUN.len()]
    )
}

/// Characters Windows does not allow in file names.
fn safe(s: &str) -> String {
    s.chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect()
}

fn many(out: &Path, n: usize) -> Result<(), String> {
    // 0.1 s of mono 8 kHz silence: real, decodable and tiny.
    let samples = vec![0.0f32; 800];
    let mut written = 0;
    let mut i = 0;
    while written < n {
        let album_no = i / TRACKS_PER_ALBUM;
        let artist_no = album_no / ALBUMS_PER_ARTIST;
        let track = i % TRACKS_PER_ALBUM + 1;
        let a = artist(artist_no);
        let album = words(album_no, 1);
        let year = 1990 + (album_no * 7) % 35;
        let title = words(i, 3);
        let dir = out.join(safe(&a)).join(safe(&format!("{year} - {album}")));
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join(safe(&format!("{track:02} {title}.wav")));
        let tags = InfoTags {
            title,
            artist: a,
            album,
            genre: GENRES[album_no % GENRES.len()].to_string(),
            date: year.to_string(),
            track: track as u32,
        };
        write_wav_tagged(&path, 8000, 1, Pcm::I16, &samples, &tags)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        written += 1;
        i += 1;
    }
    println!("{n} tagged files in {}", out.display());
    Ok(())
}

fn signals(out: &Path) -> Result<(), String> {
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let stereo = sweep(44_100, 2, 44_100, 0.5);
    let files: [(&str, Pcm, bool); 5] = [
        ("sweep-16.wav", Pcm::I16, false),
        ("sweep-24.wav", Pcm::I24, false),
        ("sweep-float.wav", Pcm::F32, false),
        ("sweep-16.aiff", Pcm::I16, true),
        ("sweep-24.aiff", Pcm::I24, true),
    ];
    for (name, pcm, aiff) in files {
        let path = out.join(name);
        let r = if aiff {
            write_aiff(&path, 44_100, 2, pcm, &stereo)
        } else {
            write_wav(&path, 44_100, 2, pcm, &stereo)
        };
        r.map_err(|e| format!("{}: {e}", path.display()))?;
    }
    println!("{} files in {}", files.len(), out.display());
    crate::fixtures_mf::write_all(out)?;
    Ok(())
}

/// Opus, WavPack and APE files made with libopus, libwavpack and the Monkey's Audio SDK.
fn vendored(out: &Path) -> Result<(), String> {
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let err = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    let stereo48 = sweep(48_000, 2, 96_000, 0.5);
    let surround = sweep(48_000, 6, 96_000, 0.3);
    let opus = [
        ("sweep.opus", 2u8, 128_000, &stereo48),
        ("sweep-5.1.opus", 6, 256_000, &surround),
    ];
    for (name, channels, bitrate, signal) in opus {
        let path = out.join(name);
        let f = OpusFixture {
            channels,
            bitrate,
            ..OpusFixture::default()
        };
        write_opus(&path, signal, &f).map_err(|e| err(&path, e))?;
    }
    let stereo = sweep(44_100, 2, 88_200, 0.5);
    let wavpack = [
        ("sweep-16.wv", Pcm::I16, None, false),
        ("sweep-24.wv", Pcm::I24, None, false),
        ("sweep-float.wv", Pcm::F32, None, false),
        ("sweep-hybrid.wv", Pcm::I16, Some(3.0), true),
        ("sweep-hybrid-lossy.wv", Pcm::I16, Some(3.0), false),
    ];
    for (name, pcm, hybrid_bits, correction) in wavpack {
        let path = out.join(name);
        let f = WavPackFixture {
            rate: 44_100,
            channels: 2,
            pcm,
            hybrid_bits,
            correction,
        };
        write_wavpack(&path, &stereo, &f).map_err(|e| err(&path, e))?;
    }
    for (name, pcm) in [("sweep-16.ape", Pcm::I16), ("sweep-24.ape", Pcm::I24)] {
        let path = out.join(name);
        write_ape(
            &path,
            44_100,
            2,
            pcm,
            &stereo,
            lorem::sys::ape::LEVEL_NORMAL,
        )
        .map_err(|e| err(&path, e))?;
    }
    println!(
        "{} Opus/WavPack/APE files in {}",
        opus.len() + wavpack.len() + 2,
        out.display()
    );
    Ok(())
}

pub fn run(_root: &Path, rest: &[String]) -> Result<(), String> {
    let mut count = None;
    let mut out = None;
    let mut album = false;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--many" => {
                let n = it
                    .next()
                    .and_then(|v| v.parse::<usize>().ok())
                    .ok_or("--many needs a number")?;
                count = Some(n);
            }
            "--flac-album" => album = true,
            "--out" => out = Some(PathBuf::from(it.next().ok_or("--out needs a folder")?)),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let default = if album {
        "lorem-flac46"
    } else if count.is_some() {
        "lorem-many"
    } else {
        "lorem-fixtures"
    };
    let out = out.unwrap_or_else(|| std::env::temp_dir().join(default));
    if album {
        return flac_album(&out);
    }
    match count {
        Some(n) => many(&out, n),
        None => signals(&out)
            .and_then(|()| cue(&out))
            .and_then(|()| vendored(&out)),
    }
}

/// Length of the first `--flac-album` track (the one that plays) and of the others.
const ALBUM_FIRST_SECS: usize = 300;
const ALBUM_OTHER_SECS: usize = 10;
const ALBUM_COVER_PX: u32 = 1000;

/// Body of a FLAC PICTURE block: a front cover (type 3) PNG of `px`×`px`.
fn flac_picture(png: &[u8], px: u32) -> Vec<u8> {
    let mime = b"image/png";
    let mut b = Vec::with_capacity(png.len() + 64);
    b.extend_from_slice(&3u32.to_be_bytes());
    b.extend_from_slice(&(mime.len() as u32).to_be_bytes());
    b.extend_from_slice(mime);
    b.extend_from_slice(&0u32.to_be_bytes()); // no description
    for v in [px, px, 32, 0] {
        b.extend_from_slice(&v.to_be_bytes());
    }
    b.extend_from_slice(&(png.len() as u32).to_be_bytes());
    b.extend_from_slice(png);
    b
}

/// Body of a VORBIS_COMMENT block.
fn vorbis_comment(comments: &[(&str, String)]) -> Vec<u8> {
    let vendor = b"Lorem fixtures";
    let mut vc = (vendor.len() as u32).to_le_bytes().to_vec();
    vc.extend_from_slice(vendor);
    vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for (key, value) in comments {
        let item = format!("{key}={value}");
        vc.extend_from_slice(&(item.len() as u32).to_le_bytes());
        vc.extend_from_slice(item.as_bytes());
    }
    vc
}

/// Whether the FLAC file at `path` has a VORBIS_COMMENT block.
fn has_vorbis_comment(path: &Path) -> Result<bool, String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut pos = 4;
    while let Some(head) = data.get(pos..pos + 4) {
        if head[0] & 0x7F == 4 {
            return Ok(true);
        }
        if head[0] & 0x80 != 0 {
            break;
        }
        let len = (usize::from(head[1]) << 16) | (usize::from(head[2]) << 8) | usize::from(head[3]);
        pos += 4 + len;
    }
    Ok(false)
}

/// The demo fixture's five albums as FLAC files (see the module documentation).
fn flac_album(out: &Path) -> Result<(), String> {
    use lorem::app::fixture::ALBUMS;
    let _com = lorem::sys::com::ComGuard::mta();
    let gfx = lorem::sys::d2d::Gfx::new().map_err(|e| e.to_string())?;
    let rate = 44_100u32;
    let first = sweep(rate, 2, rate as usize * ALBUM_FIRST_SECS, 0.5);
    let other = sweep(rate, 2, rate as usize * ALBUM_OTHER_SECS, 0.5);
    let mut encoder_note = None;
    let mut written = 0;
    let mut m3u = String::from("#EXTM3U\r\n");
    for a in ALBUMS.iter() {
        let dir = out
            .join(safe(a.album_artist))
            .join(safe(&format!("{} - {}", a.year, a.album)));
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let picture = match a.cover {
            Some(spec) => {
                let key = lorem::app::fixture::art_key(a.album_artist, a.album);
                let img = lorem::ui::art::render_cover(&gfx, &spec, ALBUM_COVER_PX, key)
                    .ok_or("cannot render a cover")?;
                let png = lorem::sys::wic::encode_png_bgra(&gfx, img.w, img.h, &img.data)
                    .map_err(|e| e.to_string())?;
                Some(flac_picture(&png, ALBUM_COVER_PX))
            }
            None => None,
        };
        let total = a.tracks.len();
        for (i, (title, _)) in a.tracks.iter().enumerate() {
            let path = dir.join(safe(&format!("{:02} {title}.flac", i + 1)));
            let signal = if written == 0 { &first } else { &other };
            if let Err(e) = write_encoded(&path, Encoded::Flac, rate, 2, Pcm::I16, signal) {
                encoder_note.get_or_insert(e);
                write_flac(&path, rate, 2, Pcm::I16, signal)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
            }
            let comments = [
                ("TITLE", title.to_string()),
                ("ARTIST", a.album_artist.to_string()),
                ("ALBUMARTIST", a.album_artist.to_string()),
                ("ALBUM", a.album.to_string()),
                ("DATE", a.year.to_string()),
                ("GENRE", a.genre.to_string()),
                ("TRACKNUMBER", (i + 1).to_string()),
                ("TRACKTOTAL", total.to_string()),
            ];
            // Media Foundation may write no VORBIS_COMMENT block: then it is added.
            let has_vc = has_vorbis_comment(&path)?;
            let refs: Vec<(&str, &str)> = if has_vc {
                comments.iter().map(|(k, v)| (*k, v.as_str())).collect()
            } else {
                Vec::new()
            };
            let mut blocks: Vec<(u8, Vec<u8>)> = Vec::new();
            if !has_vc {
                blocks.push((4, vorbis_comment(&comments)));
            }
            if let Some(p) = &picture {
                blocks.push((6, p.clone()));
            }
            flac_add_metadata(&path, &refs, &blocks)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            m3u.push_str(&format!("{}\r\n", path.display()));
            written += 1;
        }
    }
    // The playlist order (Ek A), for `scripts/measure-ram.ps1` and manual checks.
    let list = out.join("playlist.m3u8");
    std::fs::write(&list, m3u).map_err(|e| format!("{}: {e}", list.display()))?;
    if let Some(e) = encoder_note {
        println!("uncompressed FLAC frames: {e}");
    }
    println!("{written} FLAC files with covers in {}", out.display());
    Ok(())
}

/// Sample rate of the CUE image.
const CUE_RATE: u32 = 44_100;
/// Track starts of the CUE image in CD frames (75 per second): `00:00:00`,
/// `00:03:00` and `00:05:37` (5493 ms, not a whole second); the image is 8 s long.
const CUE_STARTS: [u64; 3] = [0, 225, 412];
const CUE_LENGTH_MS: u64 = 8_000;
const CUE_TONES: [f64; 3] = [440.0, 554.37, 659.25];

/// The sheet of `cue-image.wav`.
fn cue_sheet() -> String {
    let mut s = String::from(
        "REM GENRE \"Test\"\r\nREM DATE 2026\r\nPERFORMER \"Lorem Fixtures\"\r\n\
         TITLE \"Three Tones\"\r\nFILE \"cue-image.wav\" WAVE\r\n",
    );
    let names = ["A4 (440 Hz)", "C#5 (554 Hz)", "E5 (659 Hz)"];
    for (i, (frames, name)) in CUE_STARTS.iter().zip(names).enumerate() {
        let (m, sec, f) = (frames / 75 / 60, frames / 75 % 60, frames % 75);
        s.push_str(&format!(
            "  TRACK {:02} AUDIO\r\n    TITLE \"{name}\"\r\n    INDEX 01 {m:02}:{sec:02}:{f:02}\r\n",
            i + 1
        ));
    }
    s
}

/// `cue-image.wav` (stereo 16-bit, one tone per track) and `cue-image.cue`.
fn cue(out: &Path) -> Result<(), String> {
    // Sample frame of a millisecond, and of a CD frame's millisecond (as players
    // read the sheet: rounded down to whole ms).
    let frame_of = |ms: u64| (ms * u64::from(CUE_RATE) / 1000) as usize;
    let start_of = |cd: u64| frame_of(cd * 1000 / 75);
    let total = frame_of(CUE_LENGTH_MS);
    let mut samples = Vec::with_capacity(total * 2);
    for i in 0..total {
        let track = CUE_STARTS
            .iter()
            .rposition(|&s| start_of(s) <= i)
            .unwrap_or(0);
        let t = i as f64 / f64::from(CUE_RATE);
        let v = (0.25 * (std::f64::consts::TAU * CUE_TONES[track] * t).sin()) as f32;
        samples.extend([v, v]);
    }
    let image = out.join("cue-image.wav");
    write_wav(&image, CUE_RATE, 2, Pcm::I16, &samples)
        .map_err(|e| format!("{}: {e}", image.display()))?;
    let sheet = out.join("cue-image.cue");
    std::fs::write(&sheet, cue_sheet()).map_err(|e| format!("{}: {e}", sheet.display()))?;
    println!("CUE image and sheet in {}", out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_varied_and_valid() {
        assert_eq!(artist(0), "Northern Static");
        assert_eq!(artist(24), "Ömer Işık");
        assert_ne!(artist(1), artist(2));
        assert_eq!(safe("a/b:c?"), "a_b_c_");
        assert_ne!(words(0, 1), words(1, 1));
    }

    #[test]
    fn flac_metadata_blocks() {
        let png = [1u8, 2, 3];
        let p = flac_picture(&png, 1000);
        assert_eq!(&p[..4], &3u32.to_be_bytes());
        assert_eq!(&p[8..17], b"image/png");
        assert_eq!(&p[p.len() - 3..], &png);
        let vc = vorbis_comment(&[("TITLE", "Harbour Lights".to_string())]);
        assert!(vc.ends_with(b"TITLE=Harbour Lights"));
        let dir = std::env::temp_dir().join(format!("lorem-xtask-flac-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("a.flac");
        write_flac(&path, 44_100, 2, Pcm::I16, &sweep(44_100, 2, 4410, 0.5)).expect("flac");
        assert!(has_vorbis_comment(&path).expect("read"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cue_fixture_describes_three_tracks() {
        let sheet = lorem::playlist::cue::parse(&cue_sheet()).expect("sheet");
        assert_eq!(sheet.title.as_deref(), Some("Three Tones"));
        let ranges = lorem::playlist::cue::track_ranges(&sheet.files[0]);
        let starts: Vec<(u32, u64, Option<u64>)> = ranges
            .iter()
            .map(|r| (r.number, r.start_ms, r.end_ms))
            .collect();
        assert_eq!(
            starts,
            [
                (1, 0, Some(3_000)),
                (2, 3_000, Some(5_493)),
                (3, 5_493, None)
            ]
        );
        let dir = std::env::temp_dir().join(format!("lorem-xtask-cue-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        cue(&dir).expect("write");
        let tracks = lorem::tags::cue::expand_cue(&dir.join("cue-image.cue")).expect("expand");
        assert_eq!(tracks.len(), 3);
        assert_eq!(tracks[2].duration_ms, CUE_LENGTH_MS - 5_493);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

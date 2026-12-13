//! `gen-fixtures [--many N] [--out DIR]` (§9, §19): test audio files.
//!
//! * Without `--many`: WAV (16/24-bit, float) and AIFF (16/24-bit) signal files.
//!   The encoders for the other formats arrive with their decoders (Phase 11).
//! * `--many N`: N small real WAVs with `LIST`/`INFO` tags in an
//!   `Artist\Year - Album\NN Title.wav` tree, for library scan tests.
//!
//! Default output: `%TEMP%\lorem-fixtures` or `%TEMP%\lorem-many`.

use lorem::audio::fixtures::{sweep, write_aiff, write_wav, write_wav_tagged, InfoTags, Pcm};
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
    Ok(())
}

pub fn run(_root: &Path, rest: &[String]) -> Result<(), String> {
    let mut count = None;
    let mut out = None;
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
            "--out" => out = Some(PathBuf::from(it.next().ok_or("--out needs a folder")?)),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let default = if count.is_some() {
        "lorem-many"
    } else {
        "lorem-fixtures"
    };
    let out = out.unwrap_or_else(|| std::env::temp_dir().join(default));
    match count {
        Some(n) => many(&out, n),
        None => signals(&out),
    }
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
}

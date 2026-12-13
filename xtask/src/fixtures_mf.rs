//! `gen-fixtures`, encoded part (README §9): FLAC / ALAC / AAC / HE-AAC / MP3 / WMA of the
//! known test signal through the Media Foundation Sink Writer encoders, and DSF / DFF
//! through the sigma-delta modulator. An encoder this machine lacks is skipped with
//! its reason.

use lorem::audio::decoder::dsd::DffInfoText;
use lorem::audio::fixtures::Pcm;
use lorem::audio::fixtures_mf::{self as fx, Encoded};
use std::path::Path;

const RATE: u32 = 44_100;
/// 2.04 s: whole packets for every encoder (ALAC 4096, WMA 2048, AAC 1024 frames).
const FRAMES: usize = 22 * 4096;

/// Writes the encoded fixtures into `out`; returns how many were written.
pub fn write_all(out: &Path) -> Result<usize, String> {
    let signal = fx::test_signal(RATE, 2, FRAMES);
    let mut jobs: Vec<(Encoded, Pcm, String)> = Encoded::ALL
        .iter()
        .map(|&f| (f, Pcm::I16, f.file_name().to_string()))
        .collect();
    jobs.push((Encoded::Flac, Pcm::I24, "tone-24.flac".into()));
    jobs.push((Encoded::Alac, Pcm::I24, "tone-alac-24.m4a".into()));
    let mut written = 0;
    for (format, pcm, name) in jobs {
        match fx::write_encoded(&out.join(&name), format, RATE, 2, pcm, &signal) {
            Ok(()) => written += 1,
            Err(e) => println!("skipped {name}: {e}"),
        }
    }
    let dsf = out.join("tone.dsf");
    fx::write_dsf_tone(&dsf, 2_822_400, 2, 1.0, None)
        .map_err(|e| format!("{}: {e}", dsf.display()))?;
    let dff = out.join("tone.dff");
    let text = DffInfoText {
        artist: Some("Lorem"),
        title: Some("Test tone"),
    };
    fx::write_dff_tone(&dff, 2_822_400, 2, 1.0, text)
        .map_err(|e| format!("{}: {e}", dff.display()))?;
    written += 2;
    println!("{written} encoded files in {}", out.display());
    Ok(written)
}

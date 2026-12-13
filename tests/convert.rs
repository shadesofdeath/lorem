//! Faz 21 acceptance: the converter writes every format from a tagged source,
//! lossless outputs are bit-exact, tags / cover / lyrics / ReplayGain travel
//! along, a CUE track converts only its region, existing files are skipped,
//! overwritten or kept, a stopped conversion leaves nothing behind and the
//! threaded runner reports every job. Everything happens in temporary folders;
//! nothing is played.

use lorem::app::converter::{Conversion, ConvertEvent, RunOptions, Tally};
use lorem::audio::decoder;
use lorem::audio::fixtures::{self, Pcm};
use lorem::library::track::TrackInfo;
use lorem::transcode::convert::{self, Codec, Existing, Failure, Job, Outcome};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const RATE: u32 = 44_100;
/// A tiny JPEG (header and end marker are all the cover code looks at).
const COVER: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01,
    0x00, 0x01, 0x00, 0x00, 0xFF, 0xD9,
];

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let d = std::env::temp_dir().join(format!("lorem-convert-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("temp dir");
        TempDir(d)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A tagged 16-bit stereo FLAC of `seconds` with a cover.jpg beside it.
fn source(dir: &Path, name: &str, seconds: f32) -> PathBuf {
    let src_dir = dir.join("src");
    std::fs::create_dir_all(&src_dir).expect("src dir");
    let path = src_dir.join(name);
    let frames = (RATE as f32 * seconds) as usize;
    let samples = fixtures::sweep(RATE, 2, frames, 0.5);
    fixtures::write_flac(&path, RATE, 2, Pcm::I16, &samples).expect("flac");
    fixtures::flac_add_metadata(
        &path,
        &[
            ("TITLE", "Harbour Lights"),
            ("ARTIST", "Northern Static"),
            ("ALBUM", "Low Tide Radio"),
            ("DATE", "2019"),
            ("TRACKNUMBER", "1"),
            ("TRACKTOTAL", "10"),
            ("GENRE", "Indie Rock"),
            ("MOOD", "Calm"),
            ("LYRICS", "the radio crackles a coastline away"),
            ("REPLAYGAIN_TRACK_GAIN", "-6.50 dB"),
            ("REPLAYGAIN_TRACK_PEAK", "0.980000"),
        ],
        &[],
    )
    .expect("tags");
    std::fs::write(src_dir.join("cover.jpg"), COVER).expect("cover");
    path
}

fn info(path: &Path) -> TrackInfo {
    lorem::tags::read::read(path).expect("read tags")
}

fn decode_all(path: &Path) -> (decoder::Spec, Vec<f32>) {
    let mut d = decoder::open(path).expect("decode");
    let spec = d.spec().clone();
    let mut all = Vec::new();
    let mut buf = vec![0.0f32; 4096 * usize::from(spec.channels)];
    loop {
        let n = d.read(&mut buf).expect("read");
        if n == 0 {
            break;
        }
        all.extend_from_slice(&buf[..n * usize::from(spec.channels)]);
    }
    (spec, all)
}

fn run(job: &Job, codec: Codec, q: u32, existing: Existing) -> Result<Outcome, Failure> {
    let cancel = AtomicBool::new(false);
    convert::convert(job, codec, q, existing, &cancel, &mut |_| {})
}

fn job(track: &TrackInfo, dest: PathBuf) -> Job {
    Job {
        track: track.clone(),
        dest,
    }
}

#[test]
fn lossless_outputs_are_bit_exact() {
    let dir = TempDir::new("lossless");
    let src = source(&dir.0, "a.flac", 1.5);
    let t = info(&src);
    let (_, want) = decode_all(&src);
    for codec in [
        Codec::Flac,
        Codec::Wav,
        Codec::WavPack,
        Codec::Ape,
        Codec::Alac,
    ] {
        if !codec.available() {
            eprintln!("{codec:?}: no system encoder, skipped");
            continue;
        }
        let dest = dir
            .0
            .join("out")
            .join(format!("a-{}.{}", codec.key(), codec.extension()));
        let r = run(
            &job(&t, dest.clone()),
            codec,
            codec.default_quality(),
            Existing::Skip,
        );
        assert!(
            matches!(&r, Ok(Outcome::Converted { path, warning: None }) if *path == dest),
            "{codec:?}: {r:?}"
        );
        assert!(!convert::temp_path(&dest).exists());
        let (spec, got) = decode_all(&dest);
        assert_eq!((spec.rate, spec.channels), (RATE, 2), "{codec:?}");
        if codec == Codec::Alac {
            // The system ALAC encoder pads its last packet to 4096 frames with
            // silence the container does not mark: the audio itself is exact.
            assert!(got.len() >= want.len() && got.len() - want.len() < 4096 * 2);
            assert!(
                got[want.len()..].iter().all(|s| *s == 0.0),
                "padding is silent"
            );
            assert!(got[..want.len()] == want[..], "ALAC: samples differ");
            continue;
        }
        assert_eq!(got.len(), want.len(), "{codec:?} length");
        assert!(got == want, "{codec:?}: samples differ");
    }
}

#[test]
fn lossy_outputs_have_the_right_length() {
    let dir = TempDir::new("lossy");
    let src = source(&dir.0, "a.flac", 2.0);
    let t = info(&src);
    for codec in [
        Codec::Opus,
        Codec::Mp3,
        Codec::Aac,
        Codec::HeAac,
        Codec::Wma,
    ] {
        if !codec.available() {
            eprintln!("{codec:?}: no system encoder, skipped");
            continue;
        }
        let dest = dir
            .0
            .join("out")
            .join(format!("a-{}.{}", codec.key(), codec.extension()));
        let r = run(
            &job(&t, dest.clone()),
            codec,
            codec.default_quality(),
            Existing::Skip,
        );
        assert!(
            matches!(r, Ok(Outcome::Converted { .. })),
            "{codec:?}: {r:?}"
        );
        let (spec, got) = decode_all(&dest);
        let seconds = got.len() as f64 / f64::from(spec.channels) / f64::from(spec.rate);
        // Packet rounding (AAC 1024, WMA 2048 frames) and HE-AAC's delay stay well
        // under a tenth of a second.
        assert!((seconds - 2.0).abs() < 0.1, "{codec:?}: {seconds} s");
    }
}

#[test]
fn tags_cover_lyrics_and_replaygain_travel_along() {
    let dir = TempDir::new("tags");
    let src = source(&dir.0, "a.flac", 1.0);
    let t = info(&src);
    assert_eq!(t.title, "Harbour Lights");
    for codec in [
        Codec::Flac,
        Codec::Opus,
        Codec::Mp3,
        Codec::Aac,
        Codec::WavPack,
    ] {
        if !codec.available() {
            continue;
        }
        let dest = dir.0.join("out").join(format!("a.{}", codec.extension()));
        let r = run(
            &job(&t, dest.clone()),
            codec,
            codec.default_quality(),
            Existing::Overwrite,
        );
        assert!(
            matches!(r, Ok(Outcome::Converted { warning: None, .. })),
            "{codec:?}: {r:?}"
        );
        let out = info(&dest);
        assert_eq!(
            (
                out.title.as_str(),
                out.artist.as_str(),
                out.album.as_str(),
                out.date.as_str(),
                out.genre.as_str(),
                out.track_no,
                out.track_total,
            ),
            (
                "Harbour Lights",
                "Northern Static",
                "Low Tide Radio",
                "2019",
                "Indie Rock",
                1,
                10
            ),
            "{codec:?}"
        );
        let gain = out.rg_track_gain.expect("track gain");
        assert!((gain + 6.5).abs() < 0.01, "{codec:?}: {gain}");
        assert_eq!(
            lorem::art::local::embedded_picture(&dest).as_deref(),
            Some(COVER),
            "{codec:?} cover"
        );
        // APE tags (WavPack, Monkey's Audio) hold no embedded lyrics.
        let lyrics = lorem::lyrics::embedded::read(&dest);
        if codec.embeds_lyrics() {
            let lyrics = lyrics.expect("lyrics");
            assert_eq!(lyrics.text.trim(), "the radio crackles a coastline away");
        }
        // A non-standard field too.
        let fields = lorem::tags::fields::read_fields(&dest).expect("fields");
        assert!(
            fields
                .fields
                .iter()
                .any(|f| f.name == "MOOD" && f.values == ["Calm"]),
            "{codec:?}: {:?}",
            fields.fields
        );
    }
}

#[test]
fn a_cue_track_converts_only_its_region() {
    let dir = TempDir::new("cue");
    let src = source(&dir.0, "image.flac", 3.0);
    let (_, whole) = decode_all(&src);
    let t = TrackInfo {
        path: src.to_string_lossy().into_owned(),
        subsong: 2,
        start_ms: 1000,
        end_ms: Some(2000),
        title: "Part Two".into(),
        artist: "Ilse Corva".into(),
        album: "Paper Satellites".into(),
        track_no: 2,
        ..TrackInfo::default()
    };
    let dest = dir.0.join("out").join("02 Part Two.flac");
    let r = run(&job(&t, dest.clone()), Codec::Flac, 5, Existing::Skip);
    assert!(matches!(r, Ok(Outcome::Converted { .. })), "{r:?}");
    let (_, got) = decode_all(&dest);
    let from = RATE as usize * 2;
    assert_eq!(got.len(), RATE as usize * 2, "one second of stereo");
    assert!(
        got[..] == whole[from..from + got.len()],
        "the region's samples"
    );
    let out = info(&dest);
    assert_eq!(
        (out.title.as_str(), out.artist.as_str(), out.track_no),
        ("Part Two", "Ilse Corva", 2)
    );
    // The image's whole-file fields (its title, its lyrics) are not copied.
    assert!(lorem::lyrics::embedded::read(&dest).is_none());
}

#[test]
fn existing_files_are_skipped_overwritten_or_kept() {
    let dir = TempDir::new("existing");
    let src = source(&dir.0, "a.flac", 0.5);
    let t = info(&src);
    let dest = dir.0.join("out").join("a.wav");
    std::fs::create_dir_all(dest.parent().expect("parent")).expect("dir");
    std::fs::write(&dest, b"old").expect("old file");
    let r = run(&job(&t, dest.clone()), Codec::Wav, 0, Existing::Skip);
    assert_eq!(r, Ok(Outcome::Skipped(dest.clone())));
    assert_eq!(std::fs::read(&dest).expect("read"), b"old");
    let r = run(&job(&t, dest.clone()), Codec::Wav, 0, Existing::KeepBoth);
    let kept = dir.0.join("out").join("a (2).wav");
    assert!(
        matches!(&r, Ok(Outcome::Converted { path, .. }) if *path == kept),
        "{r:?}"
    );
    assert_eq!(std::fs::read(&dest).expect("read"), b"old");
    let r = run(&job(&t, dest.clone()), Codec::Wav, 0, Existing::Overwrite);
    assert!(matches!(r, Ok(Outcome::Converted { .. })), "{r:?}");
    assert!(std::fs::metadata(&dest).expect("meta").len() > 1000);
    // Writing over the source itself is refused, whatever the policy.
    let r = run(&job(&t, src.clone()), Codec::Flac, 5, Existing::Overwrite);
    assert_eq!(r, Err(Failure::SameFile));
    assert!(decoder::open(&src).is_ok(), "the source is untouched");
}

#[test]
fn a_stopped_conversion_leaves_nothing_behind() {
    let dir = TempDir::new("cancel");
    let src = source(&dir.0, "long.flac", 6.0);
    let t = info(&src);
    for codec in [Codec::Flac, Codec::Opus, Codec::Ape, Codec::Mp3] {
        if !codec.available() {
            continue;
        }
        let dest = dir
            .0
            .join("out")
            .join(format!("long.{}", codec.extension()));
        let cancel = AtomicBool::new(false);
        let mut calls = 0;
        let r = convert::convert(
            &job(&t, dest.clone()),
            codec,
            codec.default_quality(),
            Existing::Skip,
            &cancel,
            &mut |_| {
                calls += 1;
                if calls == 3 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        );
        assert_eq!(r, Err(Failure::Cancelled), "{codec:?}");
        assert!(!dest.exists(), "{codec:?}: no file under the final name");
        assert!(
            !convert::temp_path(&dest).exists(),
            "{codec:?}: no temporary file"
        );
    }
}

#[test]
fn the_runner_reports_every_job() {
    let dir = TempDir::new("runner");
    let a = source(&dir.0, "a.flac", 0.5);
    let mut tracks = vec![info(&a)];
    let mut b = tracks[0].clone();
    b.title = "Static Bloom".into();
    b.track_no = 2;
    tracks.push(b);
    let mut broken = tracks[0].clone();
    broken.path = dir
        .0
        .join("src")
        .join("missing.flac")
        .to_string_lossy()
        .into_owned();
    broken.title = "Gone".into();
    broken.track_no = 3;
    tracks.push(broken);
    let mut c = tracks[0].clone();
    c.title = "Undertow".into();
    c.track_no = 4;
    tracks.push(c);
    let out = dir.0.join("out");
    let (jobs, unnamed) = convert::plan(
        &tracks,
        &out,
        lorem::library::naming::DEFAULT_TEMPLATE,
        Codec::Flac,
        Existing::Skip,
    );
    assert!(unnamed.is_empty());
    let opts = RunOptions {
        codec: Codec::Flac,
        quality: 5,
        existing: Existing::Skip,
    };
    let run = Conversion::start(jobs.clone(), opts, 2, None);
    let mut tally = Tally::new(jobs.len());
    let mut events = Vec::new();
    for _ in 0..3000 {
        for e in run.take() {
            tally.apply(&e);
            events.push(e);
        }
        if tally.done {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(tally.done, "{events:?}");
    assert_eq!(events.last(), Some(&ConvertEvent::Done));
    assert_eq!((tally.converted, tally.failed), (3, 1), "{events:?}");
    assert!(matches!(
        tally.failures.as_slice(),
        [(2, Failure::Source(_))]
    ));
    for i in 0..jobs.len() {
        assert!(events
            .iter()
            .any(|e| matches!(e, ConvertEvent::Finished { index, .. } if *index == i)));
    }
    assert!(out
        .join(r"Northern Static\Low Tide Radio\04 Undertow.flac")
        .exists());
    assert!(!out
        .join(r"Northern Static\Low Tide Radio\03 Gone.flac")
        .exists());
}

mod window {
    use lorem::app::commands::Cmd;
    use lorem::app::controller::Controller;
    use lorem::app::model::{Model, PlayStatus};
    use lorem::config::state::{ConverterState, State};
    use lorem::transcode::convert::{Codec, Existing};
    use lorem::ui::state::UiState;
    use lorem::ui::theme::{SystemTheme, ThemeMode};

    fn controller() -> Controller {
        let m = Model::demo(PlayStatus::Stopped);
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        Controller::new(m, u)
    }

    #[test]
    fn the_converter_choices_survive_a_restart() {
        let mut c = controller();
        c.converter.codec = Codec::Opus;
        c.converter.set_quality(128);
        c.converter.codec = Codec::Mp3;
        c.converter.set_quality(192);
        c.converter.folder = r"D:\Converted".into();
        c.converter.template = r"%artist%\%title%".into();
        c.converter.existing = Existing::Overwrite;
        let st = c.state_out(&State::default());
        assert_eq!(st.converter.format.as_deref(), Some("mp3"));
        assert_eq!(st.converter.quality.get("opus"), Some(&128));
        let mut c2 = controller();
        c2.apply_state(&st);
        assert_eq!(c2.converter, c.converter);
        // Unknown values keep the defaults; an unknown format is FLAC.
        let mut c3 = controller();
        c3.apply_state(&State {
            converter: ConverterState {
                format: Some("vorbis".into()),
                existing: Some("ask".into()),
                quality: [("mp3".to_string(), 999), ("flac".to_string(), 2)]
                    .into_iter()
                    .collect(),
                ..ConverterState::default()
            },
            ..State::default()
        });
        assert_eq!(c3.converter.codec, Codec::Flac);
        assert_eq!(c3.converter.existing, Existing::Skip);
        assert_eq!(c3.converter.quality(), 2);
        c3.converter.codec = Codec::Mp3;
        assert_eq!(c3.converter.quality(), 320, "out of range: the default");
    }

    #[test]
    fn convert_is_a_window_command() {
        let com = lorem::sys::com::ComGuard::mta();
        let gfx = lorem::sys::d2d::Gfx::new().expect("gfx");
        let mut c = controller();
        c.layout(&gfx, 1280, 769);
        c.take_effects();
        c.exec(&gfx, Cmd::Convert);
        assert_eq!(c.take_effects().platform, vec![Cmd::Convert]);
        drop(com);
    }
}

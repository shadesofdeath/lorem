//! Seekbar waveform engine (`audio::waveform`): real files of every format measured
//! through the decoder layer (silence, a full-scale sine, a loud first half, CUE
//! regions), resampling to pixel widths, cancellation, the disk cache (round trip,
//! invalidation, damaged files, pruning) and the background service. Everything runs
//! in temporary folders and nothing is played. The benchmark is ignored by default:
//! `cargo test --release --test waveform -- --ignored --nocapture`.

use lorem::audio::fixtures::{
    self, sweep, write_aiff, write_ape, write_flac, write_mp3_silent, write_opus, write_wav,
    write_wavpack, OpusFixture, Pcm, WavPackFixture,
};
use lorem::audio::fixtures_mf::{self as fx, Encoded};
use lorem::audio::waveform::{
    amplitude, compute, level, CacheKey, Column, ComputeFn, Region, Waveform, WaveformCache,
    WaveformError, WaveformResult, WaveformService, DEFAULT_CACHE_LIMIT, MAX_COLUMNS,
};
use lorem::sys::ape::LEVEL_NORMAL;
use lorem::tags::cue::expand_cue;
use lorem::transcode::flac::FlacEncoder;
use lorem::transcode::{Encoder, PcmSpec};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime};

const RATE: u32 = 44_100;
const WAIT: Duration = Duration::from_secs(30);

/// A temporary folder, removed on drop.
struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let d = std::env::temp_dir().join(format!("lorem-waveform-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).expect("temp dir");
        Temp(d)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn measure(path: &Path, region: Option<Region>) -> Waveform {
    let cancel = AtomicBool::new(false);
    compute(path, region, &cancel, &mut |_| {}).expect("compute")
}

/// A sine of `amp` at `hz` on every channel.
fn sine(rate: u32, channels: u16, frames: usize, hz: f64, amp: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames * usize::from(channels));
    for i in 0..frames {
        let v = (2.0 * std::f64::consts::PI * hz * i as f64 / f64::from(rate)).sin() as f32;
        out.extend(std::iter::repeat_n(v * amp, usize::from(channels)));
    }
    out
}

/// `seconds` of the test sweep at 0.8, then as long silent.
fn loud_then_silent(rate: u32, channels: u16, seconds: f64) -> Vec<f32> {
    let mut s = sweep(rate, channels, (f64::from(rate) * seconds) as usize, 0.8);
    s.resize(2 * s.len(), 0.0);
    s
}

/// Centre (ms) of column `i` of `n` spanning `duration` ms.
fn centre_ms(i: usize, n: usize, duration: u64) -> u64 {
    (2 * i as u64 + 1) * duration / (2 * n as u64)
}

/// Asserts a loud first half (peak at least −7 dBFS, RMS above −22 dBFS) and a second
/// half whose peaks stay at or below `quiet`, ignoring columns within `guard` ms of the
/// start, the middle and the end.
fn assert_loud_then_silent(w: &Waveform, what: &str, guard: u64, quiet: u8) {
    let (n, d) = (w.len(), w.duration_ms());
    assert!(n > 0, "{what}: no columns");
    let mid = d / 2;
    let (mut loud, mut silent) = (0, 0);
    for (i, c) in w.raw().iter().enumerate() {
        let t = centre_ms(i, n, d);
        if t < guard || t + guard > d {
            continue;
        }
        if t + guard < mid {
            assert!(
                c.peak >= 200 && c.rms >= 160,
                "{what}: column {i} at {t} ms is {c:?}"
            );
            loud += 1;
        } else if t > mid + guard {
            assert!(c.peak <= quiet, "{what}: column {i} at {t} ms is {c:?}");
            silent += 1;
        }
    }
    assert!(
        loud > n / 4 && silent > n / 4,
        "{what}: {loud} / {silent} of {n}"
    );
}

/// The service's next answer.
fn answer(s: &WaveformService) -> WaveformResult {
    let t0 = Instant::now();
    loop {
        if let Some(r) = s.take() {
            return r;
        }
        assert!(t0.elapsed() < WAIT, "no answer");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn wait_idle(s: &WaveformService) {
    let t0 = Instant::now();
    while !s.is_idle() {
        assert!(t0.elapsed() < WAIT, "never idle");
        std::thread::sleep(Duration::from_millis(2));
    }
}

// ---- measuring ----------------------------------------------------------------------

#[test]
fn silence_measures_as_zero_columns() {
    let tmp = Temp::new("silence");
    let wav = tmp.path("silence.wav");
    write_wav(&wav, RATE, 2, Pcm::I16, &vec![0.0; RATE as usize * 2 * 3]).expect("wav");
    let w = measure(&wav, None);
    assert_eq!(w.duration_ms(), 3000);
    // About 10 ms a column for a short track.
    assert!((290..=300).contains(&w.len()), "{}", w.len());
    assert!(w.raw().iter().all(|c| *c == Column::default()));
    assert!(w.columns(800).iter().all(|c| *c == Column::default()));

    // Silent MP3 frames and DSD silence through their decoders.
    let mp3 = tmp.path("silence.mp3");
    write_mp3_silent(&mp3, 2, 100).expect("mp3");
    let dsf = tmp.path("silence.dsf");
    fixtures::write_dsf(&dsf, 2_822_400, 2, 1_411_200, None).expect("dsf");
    for path in [&mp3, &dsf] {
        let w = measure(path, None);
        assert!(w.len() >= 50, "{}", path.display());
        assert!(
            w.raw().iter().all(|c| *c == Column::default()),
            "{}: {:?}",
            path.display(),
            w.raw().iter().max_by_key(|c| c.peak)
        );
    }
}

#[test]
fn full_scale_sine_gives_constant_high_columns() {
    let tmp = Temp::new("sine");
    let wav = tmp.path("sine.wav");
    write_wav(
        &wav,
        RATE,
        2,
        Pcm::I16,
        &sine(RATE, 2, 441_000, 1000.0, 1.0),
    )
    .expect("wav");
    let flac = tmp.path("sine.flac");
    let rate = 48_000;
    write_flac(
        &flac,
        rate,
        1,
        Pcm::I24,
        &sine(rate, 1, 480_000, 1000.0, 1.0),
    )
    .expect("flac");
    for path in [&wav, &flac] {
        let w = measure(path, None);
        assert_eq!(w.duration_ms(), 10_000, "{}", path.display());
        assert!(w.len() > 900, "{}", w.len());
        // Peak 0 dBFS, RMS −3 dBFS in every column.
        for (i, c) in w.raw().iter().enumerate() {
            assert!(
                c.peak >= 254 && (241..=243).contains(&c.rms),
                "{} column {i}: {c:?}",
                path.display()
            );
        }
    }
}

#[test]
fn loud_first_half_shows_where_it_is() {
    let tmp = Temp::new("half");
    let wav = tmp.path("half.wav");
    write_wav(&wav, RATE, 2, Pcm::I16, &loud_then_silent(RATE, 2, 3.0)).expect("wav");
    let w = measure(&wav, None);
    assert_eq!(w.duration_ms(), 6000);
    assert_loud_then_silent(&w, "wav", 0, 0);
    // The change is in the middle column, to the column.
    let n = w.len();
    let first_silent = w.raw().iter().position(|c| c.peak == 0).expect("silent");
    assert!(first_silent.abs_diff(n / 2) <= 1, "{first_silent} of {n}");
    assert!(w.raw()[first_silent..].iter().all(|c| c.peak == 0));
}

/// Writes the loud-then-silent signal as `file` with `write` (3 s at `rate`, stereo).
fn shaped(tmp: &Temp, file: &str, rate: u32, write: impl FnOnce(&Path, &[f32])) -> PathBuf {
    let path = tmp.path(file);
    write(&path, &loud_then_silent(rate, 2, 1.5));
    path
}

#[test]
fn every_format_measures_the_same_shape() {
    let tmp = Temp::new("formats");
    let lossless = [
        shaped(&tmp, "s24.wav", 48_000, |p, s| {
            write_wav(p, 48_000, 2, Pcm::I24, s).expect("wav")
        }),
        shaped(&tmp, "s16.aiff", RATE, |p, s| {
            write_aiff(p, RATE, 2, Pcm::I16, s).expect("aiff")
        }),
        shaped(&tmp, "verbatim.flac", RATE, |p, s| {
            write_flac(p, RATE, 2, Pcm::I16, s).expect("flac")
        }),
        shaped(&tmp, "lpc.flac", RATE, |p, s| {
            let spec = PcmSpec {
                rate: RATE,
                channels: 2,
                mask: 0,
            };
            let mut enc = FlacEncoder::create(p, spec, 16, 5, false).expect("flac");
            enc.write(s).expect("encode");
            Box::new(enc).finish().expect("finish");
        }),
        shaped(&tmp, "s16.wv", RATE, |p, s| {
            let f = WavPackFixture {
                rate: RATE,
                channels: 2,
                pcm: Pcm::I16,
                hybrid_bits: None,
                correction: false,
            };
            write_wavpack(p, s, &f).expect("wavpack")
        }),
        shaped(&tmp, "s16.ape", RATE, |p, s| {
            write_ape(p, RATE, 2, Pcm::I16, s, LEVEL_NORMAL).expect("ape")
        }),
    ];
    for path in &lossless {
        let w = measure(path, None);
        assert_eq!(w.duration_ms(), 3000, "{}", path.display());
        assert_loud_then_silent(&w, &path.display().to_string(), 20, 0);
    }
    let opus = shaped(&tmp, "lossy.opus", 48_000, |p, s| {
        write_opus(p, s, &OpusFixture::default()).expect("opus");
    });
    let w = measure(&opus, None);
    assert_eq!(w.duration_ms(), 3000);
    assert_loud_then_silent(&w, "opus", 150, 40);

    // Media Foundation encoders (when this machine has them): MP3 / AAC / ALAC read
    // by Symphonia, HE-AAC and WMA by Media Foundation.
    for format in [
        Encoded::Mp3,
        Encoded::Aac,
        Encoded::Alac,
        Encoded::HeAac,
        Encoded::Wma,
    ] {
        let path = tmp.path(format.file_name());
        let signal = loud_then_silent(RATE, 2, 1.5);
        if let Err(e) = fx::write_encoded(&path, format, RATE, 2, Pcm::I16, &signal) {
            eprintln!("skipped: {e}");
            continue;
        }
        let w = measure(&path, None);
        let what = format!("{format:?}");
        assert!(
            w.duration_ms().abs_diff(3000) <= 150,
            "{what}: {} ms",
            w.duration_ms()
        );
        if format.is_lossless() {
            assert_loud_then_silent(&w, &what, 20, 0);
        } else {
            assert_loud_then_silent(&w, &what, 250, 40);
        }
    }

    // DSD: a 1 kHz tone at half scale, measured as the converter plays it (−6 dB).
    let dsf = tmp.path("tone.dsf");
    fx::write_dsf_tone(&dsf, 2_822_400, 2, 0.5, None).expect("dsf");
    let w = measure(&dsf, None);
    assert_eq!(w.duration_ms(), 500);
    let n = w.len();
    for c in &w.raw()[2..n - 2] {
        assert!(c.peak.abs_diff(level(0.25)) <= 2, "{c:?}");
    }
}

#[test]
fn cue_regions_measure_only_their_range() {
    let tmp = Temp::new("cue");
    // 0–2 s silent, 2–4 s loud, 4–6 s a −20 dBFS sine.
    let two = 2 * RATE as usize;
    let mut image = vec![0.0f32; 2 * two];
    image.extend(sweep(RATE, 2, two, 0.8));
    image.extend(sine(RATE, 2, two, 1000.0, 0.1));
    write_wav(&tmp.path("image.wav"), RATE, 2, Pcm::I16, &image).expect("image");
    let sheet = "PERFORMER \"Lorem Band\"\r\nTITLE \"Regions\"\r\nFILE \"image.wav\" WAVE\r\n\
                 \x20 TRACK 01 AUDIO\r\n    TITLE \"Quiet\"\r\n    INDEX 01 00:00:00\r\n\
                 \x20 TRACK 02 AUDIO\r\n    TITLE \"Loud\"\r\n    INDEX 01 00:02:00\r\n\
                 \x20 TRACK 03 AUDIO\r\n    TITLE \"Soft\"\r\n    INDEX 01 00:04:00\r\n";
    fs::write(tmp.path("album.cue"), sheet).expect("cue");
    let tracks = expand_cue(&tmp.path("album.cue")).expect("expand");
    let regions: Vec<Region> = tracks.iter().map(|t| (t.start_ms, t.end_ms)).collect();
    assert_eq!(regions, [(0, Some(2000)), (2000, Some(4000)), (4000, None)]);
    let waves: Vec<Waveform> = tracks
        .iter()
        .map(|t| measure(Path::new(&t.path), Some((t.start_ms, t.end_ms))))
        .collect();
    for w in &waves {
        assert_eq!(w.duration_ms(), 2000);
        assert!(w.len() >= 190, "{}", w.len());
    }
    assert!(waves[0].raw().iter().all(|c| *c == Column::default()));
    assert!(waves[1].raw().iter().all(|c| c.peak >= 200 && c.rms >= 160));
    for c in waves[2].raw() {
        assert!(c.peak.abs_diff(level(0.1)) <= 1, "{c:?}");
        assert!(c.rms.abs_diff(level(0.1 / 2f32.sqrt())) <= 1, "{c:?}");
    }
    // A region across a boundary: silent, then loud from its middle on.
    let w = measure(&tmp.path("image.wav"), Some((1000, Some(3000))));
    assert_eq!(w.duration_ms(), 2000);
    let n = w.len();
    let first_loud = w.raw().iter().position(|c| c.peak > 0).expect("loud");
    assert!(first_loud.abs_diff(n / 2) <= 1, "{first_loud} of {n}");
    assert!(w.raw()[..first_loud].iter().all(|c| c.peak == 0));
    assert!(w.raw()[first_loud + 1..].iter().all(|c| c.peak >= 200));
    // The whole file is not any of its regions.
    let whole = measure(&tmp.path("image.wav"), None);
    assert_eq!(whole.duration_ms(), 6000);
    assert!(waves.iter().all(|w| *w != whole));
}

#[test]
fn resampling_to_pixel_widths() {
    let tmp = Temp::new("resample");
    let wav = tmp.path("half.wav");
    write_wav(&wav, RATE, 2, Pcm::I16, &loud_then_silent(RATE, 2, 3.0)).expect("wav");
    let w = measure(&wav, None);
    let n = w.len();
    let top = w.raw().iter().map(|c| c.peak).max().expect("columns");
    assert_eq!(w.columns(n), w.raw());
    for width in [1, 2, 7, 100, 333, n - 1, n + 1, 1000, 5000] {
        let cols = w.columns(width);
        assert_eq!(cols.len(), width);
        // Loud on the left, silent on the right; the change takes a pixel when
        // shrinking, a column when stretching.
        let guard = 1.0 / width as f64 + 1.0 / n as f64;
        for (x, c) in cols.iter().enumerate() {
            let at = (2 * x + 1) as f64 / (2 * width) as f64;
            if at < 0.5 - guard {
                assert!(c.peak >= 200, "width {width}, pixel {x}: {c:?}");
            } else if at > 0.5 + guard {
                assert_eq!(c.peak, 0, "width {width}, pixel {x}");
            }
        }
        if width <= n {
            // Merging keeps the highest peak.
            assert_eq!(cols.iter().map(|c| c.peak).max(), Some(top));
        }
    }
    // One pixel over loud and silent halves: the RMS power halves (−3 dB).
    let two = w.columns(2);
    let one = w.columns(1)[0];
    assert_eq!(one.peak, top);
    assert!(
        one.rms.abs_diff(level(amplitude(two[0].rms) / 2f32.sqrt())) <= 1,
        "{one:?} from {two:?}"
    );
    // Stretching repeats a lone column; an empty waveform draws as silence.
    let lone = Waveform::new(vec![Column { peak: 99, rms: 50 }], 10);
    assert_eq!(lone.columns(4), [Column { peak: 99, rms: 50 }; 4]);
    assert_eq!(Waveform::default().columns(3), [Column::default(); 3]);
    assert!(w.columns(0).is_empty());
}

#[test]
fn cancelling_stops_promptly() {
    let tmp = Temp::new("cancel");
    let wav = tmp.path("long.wav");
    write_wav(
        &wav,
        RATE,
        2,
        Pcm::I16,
        &sine(RATE, 2, 30 * RATE as usize, 440.0, 0.5),
    )
    .expect("wav");
    // Already cancelled: nothing is decoded.
    let cancel = AtomicBool::new(true);
    let mut reports = 0;
    let r = compute(&wav, None, &cancel, &mut |_| reports += 1);
    assert_eq!(r, Err(WaveformError::Cancelled));
    assert_eq!(reports, 0);
    // Cancelled at the first progress report: the next block is never decoded.
    let cancel = AtomicBool::new(false);
    let mut seen = Vec::new();
    let t0 = Instant::now();
    let r = compute(&wav, None, &cancel, &mut |p| {
        seen.push(p);
        cancel.store(true, Ordering::Relaxed);
    });
    assert_eq!(r, Err(WaveformError::Cancelled));
    assert_eq!(seen, [0.01]);
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    // Not cancelled: every percent once, ending at 1.
    let cancel = AtomicBool::new(false);
    let mut seen = Vec::new();
    measure_with(&wav, &cancel, &mut seen);
    assert_eq!(seen.len(), 100);
    assert_eq!(seen.last(), Some(&1.0));
    assert!(seen.windows(2).all(|p| p[0] < p[1]));
}

fn measure_with(path: &Path, cancel: &AtomicBool, seen: &mut Vec<f32>) {
    compute(path, None, cancel, &mut |p| seen.push(p)).expect("compute");
}

// ---- cache --------------------------------------------------------------------------

/// A small waveform for cache tests (`columns` columns).
fn small(columns: usize, peak: u8) -> Waveform {
    Waveform::new(
        vec![
            Column {
                peak,
                rms: peak / 2
            };
            columns
        ],
        1000,
    )
}

#[test]
fn cache_round_trip() {
    let tmp = Temp::new("cache-trip");
    let wav = tmp.path("Track.wav");
    write_wav(&wav, RATE, 2, Pcm::I16, &loud_then_silent(RATE, 2, 1.0)).expect("wav");
    let cache = WaveformCache::new(tmp.path("waveforms"), DEFAULT_CACHE_LIMIT);
    let key = CacheKey::of(&wav, None).expect("key");
    assert_eq!(cache.load(&key), None);
    let w = measure(&wav, None);
    cache.store(&key, &w).expect("store");
    assert_eq!(cache.load(&key), Some(w.clone()));
    // A whole-file region is the whole file; the path's case does not matter.
    assert_eq!(CacheKey::of(&wav, Some((0, None))), Some(key.clone()));
    let upper = PathBuf::from(wav.to_string_lossy().to_uppercase());
    assert_eq!(
        cache.load(&CacheKey::of(&upper, None).expect("key")),
        Some(w)
    );
    // One small file with the magic in front.
    let file = cache.path(&key);
    let bytes = fs::read(&file).expect("entry");
    assert!(bytes.starts_with(b"LOREMWF\0"));
    assert!(bytes.len() < 2 * MAX_COLUMNS + 1024, "{}", bytes.len());
    assert_eq!(cache.total_size(), bytes.len() as u64);
    // No temporary file is left behind.
    let names: Vec<String> = fs::read_dir(cache.dir())
        .expect("dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(names[0].ends_with(".wf"));
}

#[test]
fn cache_misses_when_the_file_changes() {
    let tmp = Temp::new("cache-change");
    let wav = tmp.path("a.wav");
    write_wav(&wav, RATE, 1, Pcm::I16, &vec![0.25; RATE as usize]).expect("wav");
    let cache = WaveformCache::new(tmp.path("waveforms"), DEFAULT_CACHE_LIMIT);
    let key = CacheKey::of(&wav, None).expect("key");
    cache.store(&key, &small(50, 200)).expect("store");
    assert!(cache.load(&key).is_some());
    // Another region of the same file.
    assert_eq!(
        cache.load(&CacheKey::of(&wav, Some((0, Some(500)))).expect("key")),
        None
    );
    assert_eq!(
        cache.load(&CacheKey::of(&wav, Some((10, None))).expect("key")),
        None
    );
    // A new modification time.
    let later = SystemTime::now() + Duration::from_secs(3600);
    File::options()
        .write(true)
        .open(&wav)
        .and_then(|f| f.set_modified(later))
        .expect("touch");
    let touched = CacheKey::of(&wav, None).expect("key");
    assert_ne!(touched, key);
    assert_eq!(cache.load(&touched), None);
    cache.store(&touched, &small(50, 100)).expect("store");
    assert_eq!(cache.load(&touched), Some(small(50, 100)));
    // A new size (same modification time).
    File::options()
        .append(true)
        .open(&wav)
        .and_then(|mut f| {
            f.write_all(&[0; 16])?;
            f.set_modified(later)
        })
        .expect("append");
    let grown = CacheKey::of(&wav, None).expect("key");
    assert_ne!(grown, touched);
    assert_eq!(cache.load(&grown), None);
}

#[test]
fn damaged_cache_files_are_misses() {
    let tmp = Temp::new("cache-damage");
    let wav = tmp.path("a.wav");
    write_wav(&wav, RATE, 1, Pcm::I16, &vec![0.25; RATE as usize]).expect("wav");
    let foreign = tmp.path("foreign.wav");
    write_wav(&foreign, 8000, 1, Pcm::I16, &vec![0.5; 4000]).expect("wav");
    let cache = WaveformCache::new(tmp.path("waveforms"), DEFAULT_CACHE_LIMIT);
    let key = CacheKey::of(&wav, None).expect("key");
    let w = small(300, 180);
    cache.store(&key, &w).expect("store");
    let file = cache.path(&key);
    let good = fs::read(&file).expect("entry");
    let mut flipped = good.clone();
    flipped[good.len() / 2] ^= 0x01;
    let mut wrong_version = good.clone();
    wrong_version[8] = 9;
    let damages: Vec<(&str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        ("truncated", good[..good.len() / 2].to_vec()),
        ("one byte short", good[..good.len() - 1].to_vec()),
        ("zeros", vec![0; good.len()]),
        ("flipped", flipped),
        ("version", wrong_version),
        ("foreign", fs::read(&foreign).expect("foreign")),
        ("longer", [good.as_slice(), b"tail"].concat()),
    ];
    for (what, bytes) in damages {
        fs::write(&file, bytes).expect("damage");
        assert_eq!(cache.load(&key), None, "{what}");
        // Storing again repairs it.
        cache.store(&key, &w).expect("store");
        assert_eq!(cache.load(&key), Some(w.clone()), "{what}");
    }
    // A folder where the entry belongs is a miss too, and storing fails cleanly.
    fs::remove_file(&file).expect("remove");
    fs::create_dir(&file).expect("dir");
    assert_eq!(cache.load(&key), None);
    assert!(cache.store(&key, &w).is_err());
}

#[test]
fn cache_prunes_least_recently_used_over_the_limit() {
    let tmp = Temp::new("cache-prune");
    let wav = tmp.path("a.wav");
    write_wav(&wav, RATE, 1, Pcm::I16, &vec![0.25; RATE as usize]).expect("wav");
    // Different regions of one file are different entries of one size.
    let key = |i: u64| CacheKey::of(&wav, Some((i, Some(1000)))).expect("key");
    let probe = WaveformCache::new(tmp.path("probe"), DEFAULT_CACHE_LIMIT);
    probe.store(&key(0), &small(100, 1)).expect("store");
    let size = probe.total_size();
    assert!(size > 200);

    // Room for four and a half entries.
    let dir = tmp.path("waveforms");
    let cache = WaveformCache::new(&dir, size * 9 / 2);
    // Other files in the folder are left alone; abandoned temporary files are not.
    fs::create_dir_all(&dir).expect("dir");
    fs::write(dir.join("notes.txt"), vec![b'x'; 10_000]).expect("notes");
    let stale = dir.join("0123456789abcdef.wf.1-1.tmp");
    File::create(&stale)
        .and_then(|f| f.set_modified(SystemTime::now() - Duration::from_secs(3600)))
        .expect("stale");
    for i in 1..=4 {
        cache.store(&key(i), &small(100, i as u8)).expect("store");
    }
    assert_eq!(cache.total_size(), 4 * size);
    // Using the oldest makes it the newest.
    assert!(cache.load(&key(1)).is_some());
    cache.store(&key(5), &small(100, 5)).expect("store");
    let left: Vec<u64> = (1..=5).filter(|&i| cache.load(&key(i)).is_some()).collect();
    assert_eq!(left, [1, 4, 5]);
    assert!(cache.total_size() <= cache.limit() / 8 * 7);
    assert!(dir.join("notes.txt").exists());
    assert!(!stale.exists());
    // Never more than the limit, the newest always kept.
    for i in 6..=20 {
        cache.store(&key(i), &small(100, i as u8)).expect("store");
        assert!(cache.total_size() <= cache.limit(), "after {i}");
        assert!(cache.load(&key(i)).is_some(), "{i}");
    }
    assert!(cache.load(&key(6)).is_none());
}

// ---- service ------------------------------------------------------------------------

#[test]
fn service_answers_requests() {
    let tmp = Temp::new("service");
    let wav = tmp.path("half.wav");
    write_wav(&wav, RATE, 2, Pcm::I16, &loud_then_silent(RATE, 2, 1.0)).expect("wav");
    let cache = WaveformCache::new(tmp.path("waveforms"), DEFAULT_CACHE_LIMIT);
    let service = WaveformService::start(Some(cache), None);
    assert!(service.take().is_none());
    service.request(7, &wav, None);
    let first = answer(&service);
    assert_eq!(first.key, 7);
    assert!(!first.cached);
    assert_eq!(first.waveform, Ok(measure(&wav, None)));
    // Again: from the cache.
    service.request(8, &wav, None);
    let again = answer(&service);
    assert_eq!((again.key, again.cached), (8, true));
    assert_eq!(again.waveform, first.waveform);
    // A region, a missing file and a stream.
    service.request(9, &wav, Some((1000, None)));
    let region = answer(&service);
    assert_eq!(region.key, 9);
    assert_eq!(region.waveform, Ok(measure(&wav, Some((1000, None)))));
    service.request(10, &tmp.path("missing.flac"), None);
    let missing = answer(&service);
    assert_eq!(missing.key, 10);
    assert_eq!(
        missing.waveform,
        Err(WaveformError::Decode("file not found".into()))
    );
    service.request(11, Path::new("http://radio.example/live"), None);
    assert_eq!(answer(&service).waveform, Err(WaveformError::Stream));
    wait_idle(&service);
    assert!(service.take().is_none());
}

/// The real `compute`, except that for files named `hold*` it stops at its first
/// progress report, tells `started`, and waits there until cancelled or `release` is
/// set (at most 20 s).
fn holding_compute(started: mpsc::Sender<PathBuf>, release: Arc<AtomicBool>) -> Arc<ComputeFn> {
    Arc::new(
        move |path: &Path, region: Option<Region>, cancel: &AtomicBool| {
            let hold = path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("hold"));
            let mut first = hold;
            compute(path, region, cancel, &mut |_| {
                if std::mem::take(&mut first) {
                    let _ = started.send(path.to_path_buf());
                    let t0 = Instant::now();
                    while !cancel.load(Ordering::Relaxed)
                        && !release.load(Ordering::Relaxed)
                        && t0.elapsed() < Duration::from_secs(20)
                    {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            })
        },
    )
}

/// Two 2 s files, `hold.wav` and `other.wav`, and a cache folder.
fn two_files(tmp: &Temp) -> (PathBuf, PathBuf, PathBuf) {
    let hold = tmp.path("hold.wav");
    write_wav(&hold, RATE, 2, Pcm::I16, &loud_then_silent(RATE, 2, 1.0)).expect("wav");
    let other = tmp.path("other.wav");
    write_wav(
        &other,
        RATE,
        2,
        Pcm::I16,
        &sine(RATE, 2, 2 * RATE as usize, 440.0, 0.5),
    )
    .expect("wav");
    (hold, other, tmp.path("waveforms"))
}

fn cached(dir: &Path, path: &Path) -> bool {
    let key = CacheKey::of(path, None).expect("key");
    WaveformCache::new(dir, DEFAULT_CACHE_LIMIT)
        .load(&key)
        .is_some()
}

#[test]
fn service_new_request_cancels_the_running_one() {
    let tmp = Temp::new("service-cancel");
    let (hold, other, dir) = two_files(&tmp);
    let (tx, rx) = mpsc::channel();
    let release = Arc::new(AtomicBool::new(false));
    let cache = WaveformCache::new(&dir, DEFAULT_CACHE_LIMIT);
    let service = WaveformService::with_compute(Some(cache), None, holding_compute(tx, release));
    service.request(1, &hold, None);
    assert_eq!(rx.recv_timeout(WAIT).expect("started"), hold);
    let t0 = Instant::now();
    service.request(2, &other, None);
    let r = answer(&service);
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    assert_eq!(r.key, 2);
    assert_eq!(r.waveform, Ok(measure(&other, None)));
    wait_idle(&service);
    // The first one is never answered and never cached.
    assert!(service.take().is_none());
    assert!(!cached(&dir, &hold));
    assert!(cached(&dir, &other));

    // cancel() stops it the same way.
    service.request(3, &hold, None);
    assert_eq!(rx.recv_timeout(WAIT).expect("started"), hold);
    service.cancel();
    wait_idle(&service);
    assert!(service.take().is_none());
    assert!(!cached(&dir, &hold));
}

#[test]
fn service_reuses_a_running_job_for_the_same_track() {
    let tmp = Temp::new("service-same");
    let (hold, _, dir) = two_files(&tmp);
    let (tx, rx) = mpsc::channel();
    let release = Arc::new(AtomicBool::new(false));
    let cache = WaveformCache::new(&dir, DEFAULT_CACHE_LIMIT);
    let compute = holding_compute(tx, Arc::clone(&release));
    let service = WaveformService::with_compute(Some(cache), None, compute);
    service.request(1, &hold, None);
    assert_eq!(rx.recv_timeout(WAIT).expect("started"), hold);
    service.request(2, &hold, None);
    release.store(true, Ordering::Relaxed);
    let r = answer(&service);
    assert_eq!((r.key, r.cached), (2, false));
    assert_eq!(r.waveform, Ok(measure(&hold, None)));
    wait_idle(&service);
    // Measured once.
    assert!(rx.try_recv().is_err());
    assert!(cached(&dir, &hold));
}

#[test]
fn service_prefetches_into_the_cache() {
    let tmp = Temp::new("service-prefetch");
    let (hold, other, dir) = two_files(&tmp);
    let (tx, rx) = mpsc::channel();
    let release = Arc::new(AtomicBool::new(false));
    let cache = WaveformCache::new(&dir, DEFAULT_CACHE_LIMIT);
    let service = WaveformService::with_compute(Some(cache), None, holding_compute(tx, release));
    // A prefetch is cached, never answered; requesting it later is a cache hit.
    service.prefetch(&other, None);
    wait_idle(&service);
    assert!(service.take().is_none());
    assert!(cached(&dir, &other));
    service.request(1, &other, None);
    let r = answer(&service);
    assert_eq!((r.key, r.cached), (1, true));
    // A request comes first; the prefetch it stopped runs again afterwards.
    service.prefetch(&hold, None);
    assert_eq!(rx.recv_timeout(WAIT).expect("started"), hold);
    service.request(2, &other, None);
    assert_eq!(answer(&service).key, 2);
    assert_eq!(rx.recv_timeout(WAIT).expect("again"), hold);
    // Dropping the service stops it at once.
    let t0 = Instant::now();
    drop(service);
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    assert!(!cached(&dir, &hold));
}

#[test]
fn service_without_cache_and_dropped_while_measuring() {
    let tmp = Temp::new("service-drop");
    let (hold, other, _) = two_files(&tmp);
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let (tx, rx) = mpsc::channel();
    let inner = holding_compute(tx, Arc::new(AtomicBool::new(false)));
    let compute: Arc<ComputeFn> = Arc::new(
        move |path: &Path, region: Option<Region>, cancel: &AtomicBool| {
            counted.fetch_add(1, Ordering::Relaxed);
            inner(path, region, cancel)
        },
    );
    let service = WaveformService::with_compute(None, None, compute);
    // Without a cache every request decodes, and prefetching does nothing.
    service.prefetch(&other, None);
    assert!(service.is_idle());
    for key in [1, 2] {
        service.request(key, &other, None);
        let r = answer(&service);
        assert_eq!((r.key, r.cached), (key, false));
    }
    wait_idle(&service);
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    service.request(3, &hold, None);
    assert_eq!(rx.recv_timeout(WAIT).expect("started"), hold);
    let t0 = Instant::now();
    drop(service);
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
}

// ---- benchmark ----------------------------------------------------------------------

#[test]
#[ignore = "benchmark: cargo test --release --test waveform -- --ignored --nocapture"]
fn benchmark_five_minute_flac() {
    let tmp = Temp::new("bench");
    let frames = 300 * RATE as usize;
    // The sweep plus noise, so the encoder's residuals look like music.
    let mut signal = sweep(RATE, 2, frames, 0.6);
    let mut seed = 0x2545_f491u32;
    for s in &mut signal {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *s += ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.2;
    }
    let verbatim = tmp.path("verbatim.flac");
    write_flac(&verbatim, RATE, 2, Pcm::I16, &signal).expect("flac");
    let lpc = tmp.path("lpc.flac");
    let spec = PcmSpec {
        rate: RATE,
        channels: 2,
        mask: 0,
    };
    let mut enc = FlacEncoder::create(&lpc, spec, 16, 5, false).expect("flac");
    for chunk in signal.chunks(2 * 4096) {
        enc.write(chunk).expect("encode");
    }
    Box::new(enc).finish().expect("finish");
    let cache = WaveformCache::new(tmp.path("waveforms"), DEFAULT_CACHE_LIMIT);
    for (name, path) in [
        ("fixture FLAC (verbatim subframes)", &verbatim),
        ("FLAC level 5 (LPC, own encoder)", &lpc),
    ] {
        let size = fs::metadata(path).expect("size").len();
        let mut best = Duration::MAX;
        let mut w = Waveform::default();
        for _ in 0..3 {
            let t0 = Instant::now();
            w = measure(path, None);
            best = best.min(t0.elapsed());
        }
        assert_eq!(w.duration_ms(), 300_000);
        println!(
            "{name}: {:.1} MB, {} columns in {:.0} ms ({:.0}x real time)",
            size as f64 / 1e6,
            w.len(),
            best.as_secs_f64() * 1e3,
            300.0 / best.as_secs_f64()
        );
        let key = CacheKey::of(path, None).expect("key");
        cache.store(&key, &w).expect("store");
        let t0 = Instant::now();
        let hit = cache.load(&key);
        let load = t0.elapsed();
        assert_eq!(hit, Some(w.clone()));
        let t0 = Instant::now();
        let cols = w.columns(1920);
        let draw = t0.elapsed();
        assert_eq!(cols.len(), 1920);
        println!(
            "  cache hit {:.0} µs, columns(1920) {:.0} µs",
            load.as_secs_f64() * 1e6,
            draw.as_secs_f64() * 1e6
        );
    }
}

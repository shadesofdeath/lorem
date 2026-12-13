//! Phase 9: the album art loader thread (§12) — art panel covers from the embedded
//! picture, then the folder, then (the playing album only) MusicBrainz + Cover Art
//! Archive; the disk cache feeding later lookups; group thumbnails that never
//! download; the newest panel request winning. No network: `MockHttp`.

use lorem::app::artwork::{ArtEvent, ArtLoader, Reach};
use lorem::art::cache::Cache;
use lorem::art::lookup::{ArtRequest, RateLimiter};
use lorem::art::Source;
use lorem::audio::fixtures::{write_wav, Pcm};
use lorem::net::http::{Http, MockHttp};
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::tags::write::{write, Edit};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MB: &str = "https://musicbrainz.org/ws/2/release/";
const CAA: &str = "https://coverartarchive.org/release/";

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("lorem-artwork-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        Temp(dir)
    }

    /// A silent WAV at `rel` (folders created).
    fn wav(&self, rel: &str) -> PathBuf {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("dir");
        write_wav(&p, 44_100, 2, Pcm::I16, &[0.0; 882]).expect("wav");
        p
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    lorem::sys::wic::encode_png_bgra(&gfx, w, h, &vec![0x60; (w * h * 4) as usize]).expect("png")
}

fn req(path: &Path, album: &str, px: u32) -> ArtRequest {
    ArtRequest {
        path: path.to_path_buf(),
        artist: "Lorem Test".into(),
        album_artist: String::new(),
        album: album.into(),
        px,
    }
}

fn loader(tmp: &Temp, http: Option<Arc<MockHttp>>) -> ArtLoader {
    let cache = Arc::new(Cache::new(tmp.0.join("art"), 10 << 20));
    ArtLoader::start(
        None,
        cache,
        http.map(|h| h as Arc<dyn Http>),
        Arc::new(RateLimiter::new(0)),
    )
}

/// Events until `done` accepts one (at most 10 s).
fn wait(l: &ArtLoader, done: impl Fn(&ArtEvent) -> bool) -> Vec<ArtEvent> {
    let start = Instant::now();
    let mut all = Vec::new();
    loop {
        let evs = l.take();
        let hit = evs.iter().any(&done);
        all.extend(evs);
        if hit {
            return all;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "no answer: {all:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The last panel answer for `seq`.
fn panel(l: &ArtLoader, seq: u64, final_answer: impl Fn(&ArtEvent) -> bool) -> ArtEvent {
    wait(l, |e| {
        matches!(e, ArtEvent::Panel { seq: s, .. } if *s == seq) && final_answer(e)
    })
    .into_iter()
    .rfind(|e| matches!(e, ArtEvent::Panel { seq: s, .. } if *s == seq))
    .expect("panel answer")
}

const LOCAL: Reach = Reach {
    online: true,
    fetch: false,
};

#[test]
fn panel_covers_come_from_the_file_then_the_folder() {
    let tmp = Temp::new("local");
    let mock = Arc::new(MockHttp::new());
    let a = tmp.wav("Alpha/01 One.wav");
    write(&a, &[Edit::Cover { data: png(40, 40) }]).expect("embed");
    let b = tmp.wav("Beta/01 Two.wav");
    std::fs::write(tmp.0.join("Beta").join("Folder.PNG"), png(30, 20)).expect("folder image");
    let c = tmp.wav("Gamma/01 Three.wav");
    let l = loader(&tmp, Some(Arc::clone(&mock)));

    l.panel(1, req(&a, "Alpha", 16), LOCAL);
    match panel(&l, 1, |_| true) {
        ArtEvent::Panel {
            image: Some(img),
            source: Some(Source::Embedded),
            ..
        } => assert_eq!((img.w, img.h), (16, 16), "scaled to the panel"),
        other => panic!("embedded cover expected: {other:?}"),
    }
    l.panel(2, req(&b, "Beta", 64), LOCAL);
    match panel(&l, 2, |_| true) {
        ArtEvent::Panel {
            image: Some(img),
            source: Some(Source::Folder(p)),
            ..
        } => {
            assert_eq!((img.w, img.h), (30, 20), "never enlarged");
            assert!(p.ends_with("Folder.PNG"), "{p:?}");
        }
        other => panic!("folder cover expected: {other:?}"),
    }
    // Nothing local and not playing: the placeholder, no download.
    l.panel(3, req(&c, "Gamma", 64), LOCAL);
    match panel(&l, 3, |_| true) {
        ArtEvent::Panel {
            image: None,
            source: None,
            ..
        } => {}
        other => panic!("no cover expected: {other:?}"),
    }
    l.stop();
    assert_eq!(
        mock.request_count(),
        0,
        "§12: only the playing album goes online"
    );
}

#[test]
fn the_playing_album_is_looked_up_online_and_cached() {
    let tmp = Temp::new("online");
    let mock = Arc::new(MockHttp::new());
    let mbid = "11111111-2222-3333-4444-555555555555";
    mock.on(
        MB,
        200,
        &format!(
            r#"{{"count":1,"offset":0,"releases":[{{"id":"{mbid}","score":100,"title":"Gamma","artist-credit":[{{"name":"Lorem Test"}}]}}]}}"#
        ),
    );
    mock.on_with_headers(CAA, 200, &[], &png(50, 50));
    let c = tmp.wav("Gamma/01 Three.wav");
    let l = loader(&tmp, Some(Arc::clone(&mock)));
    let playing = Reach {
        online: true,
        fetch: true,
    };
    l.panel(1, req(&c, "Gamma", 32), playing);
    let events = wait(&l, |e| {
        matches!(
            e,
            ArtEvent::Panel {
                seq: 1,
                image: Some(_),
                ..
            }
        )
    });
    let answers: Vec<bool> = events
        .iter()
        .filter_map(|e| match e {
            ArtEvent::Panel { image, .. } => Some(image.is_some()),
            _ => None,
        })
        .collect();
    assert_eq!(
        answers,
        vec![false, true],
        "placeholder first, then the download"
    );
    match events.last() {
        Some(ArtEvent::Panel {
            image: Some(img),
            source: Some(Source::Online),
            ..
        }) => assert_eq!((img.w, img.h), (32, 32)),
        other => panic!("online cover expected: {other:?}"),
    }
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 2, "one search, one download");
    assert!(reqs[0].url.starts_with(MB), "{}", reqs[0].url);
    assert!(
        reqs[1].url.ends_with(&format!("{mbid}/front-500")),
        "{}",
        reqs[1].url
    );
    let ua = reqs[0].header_value("User-Agent").unwrap_or_default();
    assert!(
        ua.starts_with("Lorem/") && ua.contains("github.com/shadesofdeath/lorem"),
        "{ua}"
    );

    // The album's thumbnail now comes from the disk cache, without a request.
    let key = req(&c, "Gamma", 16).key();
    l.thumb(key, req(&c, "Gamma", 16), true);
    let events = wait(&l, |e| matches!(e, ArtEvent::Thumb { .. }));
    match events.last() {
        Some(ArtEvent::Thumb {
            key: k,
            px: 16,
            image: Some(img),
        }) => {
            assert_eq!(*k, key);
            assert_eq!((img.w, img.h), (16, 16));
        }
        other => panic!("cached thumbnail expected: {other:?}"),
    }
    // Online covers switched off: the downloaded one is not used either.
    l.thumb(key, req(&c, "Gamma", 20), false);
    let events = wait(&l, |e| matches!(e, ArtEvent::Thumb { px: 20, .. }));
    assert!(
        matches!(events.last(), Some(ArtEvent::Thumb { image: None, .. })),
        "{events:?}"
    );
    // Preferences › Album Art › Clear cache runs on the loader thread and
    // reports back; the downloaded cover is gone from the disk cache then.
    let (tx, rx) = std::sync::mpsc::channel();
    l.clear_cache(Box::new(move |r| {
        let _ = tx.send(r);
    }));
    let cleared = rx.recv_timeout(Duration::from_secs(10)).expect("answer");
    assert!(matches!(cleared, Ok(n) if n >= 1), "{cleared:?}");
    assert!(
        std::fs::read_dir(tmp.0.join("art"))
            .expect("art folder")
            .flatten()
            .all(|e| !e.file_name().to_string_lossy().ends_with(".png")),
        "no cover left"
    );
    l.thumb(key, req(&c, "Gamma", 24), true);
    let events = wait(&l, |e| matches!(e, ArtEvent::Thumb { px: 24, .. }));
    assert!(
        matches!(events.last(), Some(ArtEvent::Thumb { image: None, .. })),
        "{events:?}"
    );
    // A new size limit is taken on the same thread.
    l.set_cache_limit(1_000);
    l.stop();
    assert_eq!(mock.request_count(), 2, "thumbnails never download");
}

#[test]
fn the_newest_panel_request_wins() {
    let tmp = Temp::new("newest");
    let files: Vec<PathBuf> = (0..12)
        .map(|i| {
            let p = tmp.wav(&format!("Album {i}/01.wav"));
            write(
                &p,
                &[Edit::Cover {
                    data: png(8 + i, 8 + i),
                }],
            )
            .expect("embed");
            p
        })
        .collect();
    let l = loader(&tmp, None);
    for (i, f) in files.iter().enumerate() {
        l.panel(i as u64 + 1, req(f, &format!("Album {i}"), 0), LOCAL);
    }
    let events = wait(&l, |e| matches!(e, ArtEvent::Panel { seq: 12, .. }));
    let seqs: Vec<u64> = events
        .iter()
        .filter_map(|e| match e {
            ArtEvent::Panel { seq, .. } => Some(*seq),
            _ => None,
        })
        .collect();
    assert!(
        seqs.windows(2).all(|w| w[0] < w[1]),
        "answered in order: {seqs:?}"
    );
    assert_eq!(seqs.last(), Some(&12));
    match events.last() {
        Some(ArtEvent::Panel {
            image: Some(img), ..
        }) => assert_eq!(img.w, 19, "the last file's cover at its own size"),
        other => panic!("cover expected: {other:?}"),
    }
    l.stop();
}

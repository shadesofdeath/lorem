//! Album art (README §12): local lookup, disk cache and the resolution order
//! with a mock HTTP transport and an injected clock (no network, no sleeping).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use lofty::config::WriteOptions;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::tag::{Tag, TagExt, TagType};
use lorem::art::cache::{self, Cache};
use lorem::art::local;
use lorem::art::lookup::{self, ArtOptions, ArtRequest, Clock, RateLimiter, ONLINE_PX};
use lorem::art::musicbrainz;
use lorem::art::Source;
use lorem::audio::fixtures::{write_wav, Pcm};
use lorem::net::http::{Http, MockHttp, NetError, Request, Response};
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::{Gfx, PixelImage};
use lorem::sys::wic;

const MB: &str = "https://musicbrainz.org/ws/2/release/";
const CAA: &str = "https://coverartarchive.org/release/";

/// A temporary folder `lorem-art-<name>-<pid>`, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!("lorem-art-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// COM + WIC for one test (`gfx` is dropped before COM is uninitialised).
struct Env {
    gfx: Gfx,
    _com: ComGuard,
}

fn env() -> Env {
    let com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    Env { gfx, _com: com }
}

/// A solid `w`×`h` PNG of the straight-alpha BGRA colour `bgra`.
fn png(gfx: &Gfx, w: u32, h: u32, bgra: [u8; 4]) -> Vec<u8> {
    wic::encode_png_bgra(gfx, w, h, &bgra.repeat((w * h) as usize)).expect("png")
}

const RED: [u8; 4] = [0, 0, 255, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [255, 0, 0, 255];

/// A short silent WAV; `pictures` go into an ID3v2 tag.
fn wav(path: &Path, pictures: &[(PictureType, Vec<u8>)]) {
    write_wav(path, 8000, 1, Pcm::I16, &[0.0; 80]).expect("wav");
    if pictures.is_empty() {
        return;
    }
    let mut tag = Tag::new(TagType::Id3v2);
    for (i, (kind, data)) in pictures.iter().enumerate() {
        tag.push_picture(Picture::new_unchecked(
            *kind,
            Some(MimeType::Png),
            Some(format!("picture {i}")),
            data.clone(),
        ));
    }
    tag.save_to_path(path, WriteOptions::default())
        .expect("save tag");
}

fn top_left(img: &PixelImage) -> [u8; 4] {
    [img.data[0], img.data[1], img.data[2], img.data[3]]
}

/// File names of `paths`.
fn names(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

/// A virtual clock: sleeping jumps forward and is recorded.
#[derive(Default)]
struct FakeClock {
    now: Mutex<u64>,
    slept: Mutex<Vec<u64>>,
}

impl FakeClock {
    fn advance(&self, ms: u64) {
        *self.now.lock().unwrap() += ms;
    }

    fn slept(&self) -> Vec<u64> {
        self.slept.lock().unwrap().clone()
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        *self.now.lock().unwrap()
    }

    fn sleep_until_ms(&self, t: u64) {
        let mut now = self.now.lock().unwrap();
        if t > *now {
            self.slept.lock().unwrap().push(t - *now);
            *now = t;
        }
    }
}

/// [`MockHttp`] that also records the virtual time of every request.
struct TimedHttp {
    mock: MockHttp,
    clock: Arc<FakeClock>,
    log: Mutex<Vec<(u64, String)>>,
}

impl TimedHttp {
    fn new(clock: &Arc<FakeClock>) -> TimedHttp {
        TimedHttp {
            mock: MockHttp::new(),
            clock: Arc::clone(clock),
            log: Mutex::new(Vec::new()),
        }
    }

    /// Virtual times of the requests whose URL starts with `prefix`.
    fn times(&self, prefix: &str) -> Vec<u64> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, url)| url.starts_with(prefix))
            .map(|(t, _)| *t)
            .collect()
    }
}

impl Http for TimedHttp {
    fn send(&self, req: &Request) -> Result<Response, NetError> {
        self.log
            .lock()
            .unwrap()
            .push((self.clock.now_ms(), req.url.clone()));
        self.mock.send(req)
    }
}

fn search_json(id: &str, title: &str, artist: &str) -> String {
    scored_search_json(id, 100, title, artist)
}

fn scored_search_json(id: &str, score: u32, title: &str, artist: &str) -> String {
    format!(
        r#"{{"count":1,"offset":0,"releases":[{{"id":"{id}","score":{score},"title":"{title}","artist-credit":[{{"name":"{artist}"}}]}}]}}"#
    )
}

/// A request for an album without any local art (`track.flac` does not exist).
fn online_request(dir: &TempDir, album: &str, px: u32) -> ArtRequest {
    ArtRequest {
        path: dir.join("track.flac"),
        artist: "Track Artist".into(),
        album_artist: "Ilse Corva".into(),
        album: album.into(),
        px,
    }
}

fn limiter(clock: &Arc<FakeClock>) -> RateLimiter {
    RateLimiter::with_clock(musicbrainz::MIN_INTERVAL_MS, clock.clone())
}

// ---------------------------------------------------------------- local art

#[test]
fn embedded_front_cover_wins_over_earlier_pictures() {
    let e = env();
    let dir = TempDir::new("front");
    let path = dir.join("track.wav");
    let blue = png(&e.gfx, 4, 4, BLUE);
    wav(
        &path,
        &[
            (PictureType::Other, png(&e.gfx, 2, 2, RED)),
            (PictureType::CoverBack, png(&e.gfx, 3, 3, GREEN)),
            (PictureType::CoverFront, blue.clone()),
        ],
    );
    assert_eq!(local::embedded_picture(&path), Some(blue));
}

#[test]
fn embedded_without_front_cover_uses_the_first_picture() {
    let e = env();
    let dir = TempDir::new("first");
    let path = dir.join("track.wav");
    let green = png(&e.gfx, 3, 3, GREEN);
    wav(
        &path,
        &[
            (PictureType::CoverBack, green.clone()),
            (PictureType::Artist, png(&e.gfx, 2, 2, RED)),
        ],
    );
    assert_eq!(local::embedded_picture(&path), Some(green));
}

#[test]
fn files_without_pictures_have_no_embedded_art() {
    let dir = TempDir::new("nopic");
    let plain = dir.join("plain.wav");
    wav(&plain, &[]);
    assert_eq!(local::embedded_picture(&plain), None);
    assert_eq!(local::embedded_picture(&dir.join("missing.flac")), None);
    let fake = dir.join("fake.mp3");
    fs::write(&fake, "not audio at all").unwrap();
    assert_eq!(local::embedded_picture(&fake), None);
    assert_eq!(local::embedded_picture(dir.path()), None);
}

#[test]
fn folder_images_follow_the_readme_order() {
    let dir = TempDir::new("order");
    for name in [
        "Album.PNG",
        "front.jpeg",
        "FOLDER.webp",
        "folder.png",
        "cover.png",
        "cover.jpeg",
        "Cover.JPG",
        "Paper Satellites.jpg",
        "other.jpg",
        "cover.gif",
        "cover.txt",
    ] {
        fs::write(dir.join(name), b"x").unwrap();
    }
    let found = local::folder_images(dir.path(), "Paper Satellites", false);
    assert_eq!(
        names(&found),
        [
            "Cover.JPG",
            "cover.jpeg",
            "cover.png",
            "folder.png",
            "front.jpeg",
            "Album.PNG",
            "Paper Satellites.jpg"
        ]
    );
    assert_eq!(found[0], dir.join("Cover.JPG"));
    let with_webp = local::folder_images(dir.path(), "Paper Satellites", true);
    assert_eq!(
        names(&with_webp),
        [
            "Cover.JPG",
            "cover.jpeg",
            "cover.png",
            "folder.png",
            "FOLDER.webp",
            "front.jpeg",
            "Album.PNG",
            "Paper Satellites.jpg"
        ]
    );
    assert_eq!(
        local::folder_image(dir.path(), "", false),
        Some(dir.join("Cover.JPG"))
    );
    assert_eq!(local::folder_image(&dir.join("missing"), "x", true), None);
}

#[test]
fn webp_counts_only_with_the_codec_and_folders_are_skipped() {
    let dir = TempDir::new("webp");
    fs::write(dir.join("cover.webp"), b"x").unwrap();
    fs::create_dir(dir.join("folder.jpg")).unwrap();
    assert_eq!(local::folder_image(dir.path(), "", false), None);
    assert_eq!(
        local::folder_image(dir.path(), "", true),
        Some(dir.join("cover.webp"))
    );
    fs::write(dir.join("FRONT.Jpg"), b"x").unwrap();
    assert_eq!(
        local::folder_image(dir.path(), "", false),
        Some(dir.join("FRONT.Jpg"))
    );
}

#[test]
fn album_name_files_are_matched_like_users_name_them() {
    let dir = TempDir::new("albumname");
    fs::write(dir.join("ac_dc_ live_.JPG"), b"x").unwrap();
    assert_eq!(
        local::folder_image(dir.path(), "AC/DC: Live?", false),
        Some(dir.join("ac_dc_ live_.JPG"))
    );
    assert_eq!(local::safe_name("AC/DC: Live?"), "AC_DC_ Live_");
    fs::write(dir.join("IŞIKLAR.png"), b"x").unwrap();
    assert_eq!(
        local::folder_image(dir.path(), "Işıklar", false),
        Some(dir.join("IŞIKLAR.png"))
    );
    // Other names never match the album, fixed names come first.
    assert_eq!(local::folder_image(dir.path(), "Live", false), None);
    fs::write(dir.join("album.jpeg"), b"x").unwrap();
    assert_eq!(
        local::folder_image(dir.path(), "Işıklar", false),
        Some(dir.join("album.jpeg"))
    );
}

#[test]
fn find_local_prefers_embedded_then_folder_files() {
    let e = env();
    let dir = TempDir::new("findlocal");
    let cover = png(&e.gfx, 5, 5, RED);
    fs::write(dir.join("cover.png"), &cover).unwrap();
    let tagged = dir.join("tagged.wav");
    let blue = png(&e.gfx, 4, 4, BLUE);
    wav(&tagged, &[(PictureType::CoverFront, blue.clone())]);
    assert_eq!(
        local::find_local(&tagged, "Album", false),
        Some((blue, Source::Embedded))
    );
    let plain = dir.join("plain.wav");
    wav(&plain, &[]);
    assert_eq!(
        local::find_local(&plain, "Album", false),
        Some((cover, Source::Folder(dir.join("cover.png"))))
    );
    let empty = TempDir::new("findlocal-empty");
    let lonely = empty.join("lonely.wav");
    wav(&lonely, &[]);
    assert_eq!(local::find_local(&lonely, "Album", true), None);
}

// ---------------------------------------------------------------- cache

#[test]
fn cache_key_is_fnv1a64_of_folded_album_artist_and_album() {
    let k = cache::key("Northern Static", "Low Tide Radio");
    assert_eq!(
        k,
        lorem::util::text::fnv1a64(b"northern static|low tide radio")
    );
    assert_eq!(k, cache::key("  NORTHERN static ", "low tide RADIO"));
    assert_ne!(k, cache::key("Northern Static", "Low Tide Radio (Live)"));
    assert_ne!(k, cache::key("Low Tide Radio", "Northern Static"));
    assert_eq!(cache::key("IŞIK", "Çağ"), cache::key("ışık", "çağ"));
    for (artist, album) in [
        ("Northern Static", "Low Tide Radio"),
        ("Mara Velden", "Glass Orchard"),
        ("The Quiet Engines", "Signal Path"),
        ("Ilse Corva", "Paper Satellites"),
    ] {
        assert_eq!(
            cache::key(artist, album),
            lorem::app::fixture::art_key(artist, album),
            "{album}"
        );
    }
    assert_eq!(
        cache::file_name(k, 500),
        format!(
            "{:016x}_500.png",
            lorem::util::text::fnv1a64(b"northern static|low tide radio")
        )
    );
}

/// A fake cache entry of `len` bytes (the cache only checks the PNG signature).
fn entry(len: usize, fill: u8) -> Vec<u8> {
    let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
    data.resize(len, fill);
    data
}

#[test]
fn cache_put_get_remove() {
    let dir = TempDir::new("cache-rt");
    let cache = Cache::new(dir.join("art"), 10_000);
    assert_eq!(cache.get(1, 32), None);
    assert_eq!(cache.dir(), dir.join("art"));
    assert_eq!(cache.limit(), 10_000);
    let data = entry(100, 7);
    cache.put(0xABCD, 32, &data).expect("put");
    assert!(dir.join("art").join("000000000000abcd_32.png").is_file());
    assert_eq!(
        cache.path(0xABCD, 32),
        dir.join("art/000000000000abcd_32.png")
    );
    assert_eq!(cache.get(0xABCD, 32), Some(data.clone()));
    assert_eq!(cache.get(0xABCD, 64), None);
    // Replacing keeps one entry.
    let newer = entry(150, 9);
    cache.put(0xABCD, 32, &newer).expect("put");
    assert_eq!(cache.get(0xABCD, 32), Some(newer));
    assert_eq!(cache.total_size(), 150);
    let err = cache.put(1, 32, b"GIF89a").expect_err("not a png");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    cache.remove(0xABCD, 32);
    assert_eq!(cache.get(0xABCD, 32), None);
    // A damaged entry is a miss and goes away.
    fs::write(cache.path(5, 32), b"garbage").unwrap();
    assert_eq!(cache.get(5, 32), None);
    assert!(!cache.path(5, 32).exists());
    // Entries larger than the whole limit are not kept.
    cache.put(6, 32, &entry(20_000, 1)).expect("put");
    assert_eq!(cache.get(6, 32), None);
    assert!(cache.entries().is_empty());
}

#[test]
fn cache_evicts_least_recently_used_across_restarts() {
    let dir = TempDir::new("cache-lru");
    let (a, b, c, d, e) = (0xA, 0xB, 0xC, 0xD, 0xE);
    {
        let cache = Cache::new(dir.path(), 3_500);
        for key in [a, b, c] {
            cache.put(key, 100, &entry(1_000, key as u8)).expect("put");
        }
        assert!(cache.get(a, 100).is_some());
        cache.put(d, 100, &entry(1_000, 0xD)).expect("put");
        // B was the least recently used.
        let keys: Vec<u64> = cache.entries().iter().map(|x| x.key).collect();
        assert_eq!(keys, [c, a, d]);
        assert_eq!(cache.get(b, 100), None);
        assert_eq!(cache.total_size(), 3_000);
    }
    // "Restart": recency comes from the files themselves.
    let cache = Cache::new(dir.path(), 2_500);
    let keys: Vec<u64> = cache.entries().iter().map(|x| x.key).collect();
    assert_eq!(keys, [c, a, d]);
    assert!(cache.get(a, 100).is_some());
    cache.put(e, 100, &entry(1_000, 0xE)).expect("put");
    let keys: Vec<u64> = cache.entries().iter().map(|x| x.key).collect();
    assert_eq!(keys, [a, e]);
    assert!(cache.total_size() <= 2_500);
    // Sizes of the same album are separate entries.
    cache.put(e, 32, &entry(100, 0xE)).expect("put");
    let entries = cache.entries();
    assert_eq!(
        entries.last().map(|x| (x.key, x.px, x.size)),
        Some((e, 32, 100))
    );
    assert_eq!(cache.evict(), 2_100);
}

#[test]
fn cache_limit_changes_and_clear() {
    let dir = TempDir::new("cache-limit");
    let cache = Cache::new(dir.path(), 10_000);
    for key in 1..=4u64 {
        cache.put(key, 64, &entry(1_000, key as u8)).expect("put");
    }
    assert!(cache.get(1, 64).is_some());
    // Preferences › Album Art › cache size: older entries go at once.
    assert_eq!(cache.set_limit(2_500), 2_000);
    assert_eq!(cache.limit(), 2_500);
    let keys: Vec<u64> = cache.entries().iter().map(|x| x.key).collect();
    assert_eq!(keys, [4, 1], "the least recently used went first");
    // The new limit holds for later puts.
    cache.put(5, 64, &entry(1_000, 5)).expect("put");
    assert!(cache.total_size() <= 2_500);
    // A larger limit evicts nothing.
    assert_eq!(cache.set_limit(1 << 20), cache.total_size());
    // Clear cache: every entry goes, other files stay.
    let other = dir.join("notes.txt");
    fs::write(&other, b"x").unwrap();
    assert_eq!(cache.clear().expect("clear"), 2);
    assert!(cache.entries().is_empty());
    assert_eq!(cache.get(5, 64), None);
    assert!(other.exists());
    assert_eq!(cache.clear().expect("clear again"), 0);
    // The cache works on afterwards; a missing folder is simply empty.
    cache.put(7, 32, &entry(100, 7)).expect("put");
    assert_eq!(cache.total_size(), 100);
    let gone = Cache::new(dir.join("missing"), 1_000);
    assert_eq!(gone.clear().expect("no folder"), 0);
}

#[test]
fn cache_cleans_abandoned_temporary_files_only() {
    let dir = TempDir::new("cache-tmp");
    let cache = Cache::new(dir.path(), 10_000);
    let old_tmp = dir.join("00000000000000aa_32.png.1-1.tmp");
    let new_tmp = dir.join("00000000000000aa_32.png.1-2.tmp");
    let other = dir.join("notes.txt");
    for p in [&old_tmp, &new_tmp, &other] {
        fs::write(p, b"x").unwrap();
    }
    fs::File::options()
        .write(true)
        .open(&old_tmp)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(3_600))
        .unwrap();
    cache.evict();
    assert!(!old_tmp.exists());
    assert!(new_tmp.exists());
    assert!(other.exists());
}

#[test]
fn cache_survives_concurrent_readers_and_writers() {
    let dir = TempDir::new("cache-threads");
    let cache = Cache::new(dir.path(), 1_000_000);
    let payloads: Vec<Vec<u8>> = (0..4u8).map(|i| entry(2_000 + usize::from(i), i)).collect();
    std::thread::scope(|scope| {
        for t in 0..4usize {
            let cache = &cache;
            let payloads = &payloads;
            scope.spawn(move || {
                for i in 0..40usize {
                    let key = (i % 3) as u64;
                    if (i + t) % 2 == 0 {
                        cache.put(key, 64, &payloads[t]).expect("put");
                    } else if let Some(data) = cache.get(key, 64) {
                        assert!(payloads.contains(&data), "torn read");
                    }
                }
            });
        }
    });
    let entries = cache.entries();
    assert_eq!(entries.len(), 3);
    for e in entries {
        assert!(payloads.contains(&cache.get(e.key, 64).expect("entry")));
    }
    let leftovers = fs::read_dir(dir.path())
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .is_ok_and(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        })
        .count();
    assert_eq!(leftovers, 0);
}

#[test]
fn cached_png_is_scaled_with_wic() {
    let e = env();
    let source = png(&e.gfx, 64, 32, GREEN);
    let small = cache::scale_to_png(&e.gfx, &source, 16).expect("scale");
    assert_eq!(wic::image_size(&e.gfx, &small).unwrap(), (16, 8));
    let same = cache::scale_to_png(&e.gfx, &source, 0).expect("scale");
    assert_eq!(wic::image_size(&e.gfx, &same).unwrap(), (64, 32));
    let never_enlarged = cache::scale_to_png(&e.gfx, &source, 100).expect("scale");
    assert_eq!(wic::image_size(&e.gfx, &never_enlarged).unwrap(), (64, 32));
    // Straight alpha survives the premultiplied round trip.
    let half_red = png(&e.gfx, 2, 2, [0, 0, 255, 128]);
    let decoded = wic::decode_bytes(&e.gfx, &half_red, 0, 1).unwrap();
    let again = cache::to_png(&e.gfx, &decoded).expect("png");
    let decoded_again = wic::decode_bytes(&e.gfx, &again, 0, 2).unwrap();
    assert_eq!(decoded.data, decoded_again.data);
    assert!(cache::scale_to_png(&e.gfx, b"not an image", 16).is_err());
}

// ---------------------------------------------------------------- lookup

#[test]
fn local_art_never_touches_the_network_or_cache() {
    let e = env();
    let dir = TempDir::new("lookup-local");
    let cache = Cache::new(dir.join("art"), 10_000_000);
    let clock = Arc::new(FakeClock::default());
    let mock = MockHttp::new();
    let tagged = dir.join("tagged.wav");
    wav(
        &tagged,
        &[(PictureType::CoverFront, png(&e.gfx, 300, 150, BLUE))],
    );
    let req = ArtRequest {
        path: tagged,
        artist: "A".into(),
        album_artist: String::new(),
        album: "Album".into(),
        px: 100,
    };
    let opts = ArtOptions::default();
    let found =
        lookup::resolve(&req, &opts, Some(&mock), &limiter(&clock), &cache, &e.gfx).expect("art");
    assert_eq!(found.source, Source::Embedded);
    assert!(!found.from_cache);
    assert_eq!((found.image.w, found.image.h), (100, 50));
    assert_eq!(top_left(&found.image), BLUE);

    // Folder file when nothing is embedded.
    let plain = dir.join("plain.wav");
    wav(&plain, &[]);
    fs::write(dir.join("folder.png"), png(&e.gfx, 40, 40, RED)).unwrap();
    let req = ArtRequest { path: plain, ..req };
    let found =
        lookup::resolve(&req, &opts, Some(&mock), &limiter(&clock), &cache, &e.gfx).expect("art");
    assert_eq!(found.source, Source::Folder(dir.join("folder.png")));
    assert_eq!((found.image.w, found.image.h), (40, 40));
    assert_eq!(top_left(&found.image), RED);
    assert_eq!(mock.request_count(), 0);
    assert!(cache.entries().is_empty());
    assert_eq!(
        lookup::original(&req, &opts, &cache).map(|(_, s)| s),
        Some(Source::Folder(dir.join("folder.png")))
    );
}

#[test]
fn undecodable_local_candidates_are_skipped() {
    let e = env();
    let dir = TempDir::new("lookup-broken");
    let cache = Cache::new(dir.join("art"), 10_000_000);
    let clock = Arc::new(FakeClock::default());
    let track = dir.join("track.wav");
    wav(
        &track,
        &[(PictureType::CoverFront, b"definitely not an image".to_vec())],
    );
    fs::write(dir.join("cover.jpg"), b"broken jpeg").unwrap();
    fs::write(dir.join("folder.png"), png(&e.gfx, 8, 8, GREEN)).unwrap();
    let req = ArtRequest {
        path: track,
        album: "Album".into(),
        px: 64,
        ..ArtRequest::default()
    };
    let found = lookup::resolve_local(&req, &ArtOptions::default(), &e.gfx).expect("art");
    assert_eq!(found.source, Source::Folder(dir.join("folder.png")));
    let other = lookup::resolve(
        &req,
        &ArtOptions::default(),
        None,
        &limiter(&clock),
        &cache,
        &e.gfx,
    )
    .expect("art");
    assert_ne!(found.image.id, other.image.id);
}

#[test]
fn online_cover_is_downloaded_once_and_cached_per_size() {
    let e = env();
    let dir = TempDir::new("lookup-online");
    let cache = Cache::new(dir.join("art"), 10_000_000);
    let clock = Arc::new(FakeClock::default());
    let limiter = limiter(&clock);
    let mock = MockHttp::new();
    mock.on(
        MB,
        200,
        &search_json("mbid-1", "Paper Satellites", "Ilse Corva"),
    );
    mock.on_with_headers(
        CAA,
        200,
        &[("Content-Type", "image/png")],
        &png(&e.gfx, 600, 400, RED),
    );
    let opts = ArtOptions::default();
    let req = online_request(&dir, "Paper Satellites", 100);

    let found = lookup::resolve(&req, &opts, Some(&mock), &limiter, &cache, &e.gfx).expect("art");
    assert_eq!(found.source, Source::Online);
    assert!(!found.from_cache);
    assert_eq!((found.image.w, found.image.h), (100, 66));
    assert_eq!(top_left(&found.image), RED);
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(
        reqs[0].url,
        musicbrainz::search_url("Paper Satellites", "Ilse Corva")
    );
    assert_eq!(reqs[1].url, musicbrainz::cover_url("mbid-1"));
    let ua = format!(
        "Lorem/{} ( https://github.com/shadesofdeath/lorem )",
        env!("CARGO_PKG_VERSION")
    );
    for r in &reqs {
        assert_eq!(r.header_value("User-Agent"), Some(ua.as_str()));
    }
    let key = req.key();
    assert_eq!(key, cache::key("Ilse Corva", "Paper Satellites"));
    let mut sizes: Vec<u32> = cache.entries().iter().map(|x| x.px).collect();
    sizes.sort();
    assert_eq!(sizes, [100, ONLINE_PX]);
    let master = cache.get(key, ONLINE_PX).expect("master");
    assert_eq!(wic::image_size(&e.gfx, &master).unwrap(), (500, 333));

    // Same size again: from the cache, no request.
    let again = lookup::resolve(&req, &opts, Some(&mock), &limiter, &cache, &e.gfx).expect("art");
    assert!(again.from_cache);
    assert_eq!((again.image.w, again.image.h), (100, 66));
    assert_ne!(again.image.id, found.image.id);
    // Another size is scaled from the master; 0 and larger sizes get the master.
    let medium = online_request(&dir, "Paper Satellites", 200);
    let got = lookup::resolve(&medium, &opts, Some(&mock), &limiter, &cache, &e.gfx).expect("art");
    assert!(got.from_cache);
    assert_eq!((got.image.w, got.image.h), (200, 133));
    for px in [0, 960] {
        let big = online_request(&dir, "Paper Satellites", px);
        let got = lookup::resolve(&big, &opts, Some(&mock), &limiter, &cache, &e.gfx).expect("art");
        assert_eq!((got.image.w, got.image.h), (500, 333), "{px}");
    }
    assert_eq!(mock.request_count(), 2);
    assert_eq!(cache.entries().len(), 3);
    assert_eq!(
        lookup::original(&req, &opts, &cache),
        Some((master, Source::Online))
    );
}

#[test]
fn online_disabled_or_without_transport() {
    let e = env();
    let dir = TempDir::new("lookup-offline");
    let cache = Cache::new(dir.join("art"), 10_000_000);
    let clock = Arc::new(FakeClock::default());
    let limiter = limiter(&clock);
    let mock = MockHttp::new();
    mock.on(
        MB,
        200,
        &search_json("mbid-2", "Glass Orchard", "Ilse Corva"),
    );
    mock.on(CAA, 200, "unused");
    let req = online_request(&dir, "Glass Orchard", 64);
    let off = ArtOptions {
        online: false,
        ..ArtOptions::default()
    };
    assert_eq!(
        lookup::resolve(&req, &off, Some(&mock), &limiter, &cache, &e.gfx),
        None
    );
    // No transport: nothing cached yet, nothing sent.
    let on = ArtOptions::default();
    assert_eq!(
        lookup::resolve(&req, &on, None, &limiter, &cache, &e.gfx),
        None
    );
    assert_eq!(mock.request_count(), 0);

    // A cover downloaded earlier is used without a transport…
    cache
        .put(req.key(), ONLINE_PX, &png(&e.gfx, 500, 500, GREEN))
        .expect("put");
    let found = lookup::resolve(&req, &on, None, &limiter, &cache, &e.gfx).expect("cached");
    assert_eq!(found.source, Source::Online);
    assert!(found.from_cache);
    assert_eq!((found.image.w, found.image.h), (64, 64));
    // …but not when online art is switched off.
    assert_eq!(
        lookup::resolve(&req, &off, None, &limiter, &cache, &e.gfx),
        None
    );
    assert_eq!(lookup::original(&req, &off, &cache), None);
    // A blank album never goes online.
    let blank = online_request(&dir, "  ", 64);
    assert_eq!(
        lookup::resolve(&blank, &on, Some(&mock), &limiter, &cache, &e.gfx),
        None
    );
    assert_eq!(mock.request_count(), 0);
}

#[test]
fn service_unavailable_backs_off_exponentially() {
    let e = env();
    let dir = TempDir::new("lookup-503");
    let cache = Cache::new(dir.join("art"), 10_000_000);
    let clock = Arc::new(FakeClock::default());
    let limiter = limiter(&clock);
    let http = TimedHttp::new(&clock);
    http.mock.on(MB, 503, "slow down");
    http.mock.on(MB, 503, "slow down");
    http.mock
        .on(MB, 200, &search_json("mbid-3", "Signal Path", "Ilse Corva"));
    http.mock.on(CAA, 200, "placeholder");
    // CAA answers with an image after the search succeeds.
    let image = png(&e.gfx, 50, 50, BLUE);
    http.mock.on_with_headers(CAA, 200, &[], &image);
    let req = online_request(&dir, "Signal Path", 50);
    let opts = ArtOptions::default();
    // First CAA reply is not an image: no cover this time, but no back-off.
    assert_eq!(
        lookup::resolve(&req, &opts, Some(&http), &limiter, &cache, &e.gfx),
        None
    );
    assert_eq!(clock.slept(), [2_000, 4_000]);
    assert_eq!(http.times(MB), [0, 2_000, 6_000]);
    assert_eq!(http.times(CAA), [6_000]);
    assert_eq!(limiter.attempt(), 0);
    // The rate limit still applies to the next search.
    let found = lookup::resolve(&req, &opts, Some(&http), &limiter, &cache, &e.gfx).expect("art");
    assert_eq!(found.source, Source::Online);
    assert_eq!(http.times(MB), [0, 2_000, 6_000, 7_000]);
    assert_eq!(clock.slept(), [2_000, 4_000, 1_000]);
}

#[test]
fn retry_after_longer_than_the_back_off_step_is_respected() {
    let e = env();
    let dir = TempDir::new("lookup-retry-after");
    let cache = Cache::new(dir.join("art"), 10_000_000);
    let clock = Arc::new(FakeClock::default());
    let limiter = limiter(&clock);
    let http = TimedHttp::new(&clock);
    http.mock
        .on_with_headers(MB, 503, &[("Retry-After", "3")], b"");
    http.mock.on(
        MB,
        200,
        &search_json("mbid-4", "Winter Sessions", "Ilse Corva"),
    );
    http.mock
        .on_with_headers(CAA, 200, &[], &png(&e.gfx, 10, 10, GREEN));
    let req = online_request(&dir, "Winter Sessions", 10);
    let found = lookup::resolve(
        &req,
        &ArtOptions::default(),
        Some(&http),
        &limiter,
        &cache,
        &e.gfx,
    )
    .expect("art");
    assert_eq!(found.source, Source::Online);
    assert_eq!(clock.slept(), [3_000]);
    assert_eq!(http.times(MB), [0, 3_000]);
}

#[test]
fn long_back_off_skips_online_lookups_without_waiting() {
    let e = env();
    let dir = TempDir::new("lookup-skip");
    let cache = Cache::new(dir.join("art"), 10_000_000);
    let clock = Arc::new(FakeClock::default());
    let limiter = limiter(&clock);
    let http = TimedHttp::new(&clock);
    http.mock
        .on_with_headers(MB, 503, &[("Retry-After", "120")], b"");
    http.mock
        .on(MB, 200, &search_json("mbid-5", "Tidewater", "Ilse Corva"));
    http.mock
        .on_with_headers(CAA, 200, &[], &png(&e.gfx, 20, 20, RED));
    let req = online_request(&dir, "Tidewater", 20);
    let opts = ArtOptions::default();
    assert_eq!(
        lookup::resolve(&req, &opts, Some(&http), &limiter, &cache, &e.gfx),
        None
    );
    assert_eq!(http.times(MB), [0]);
    assert!(clock.slept().is_empty());
    assert_eq!(limiter.attempt(), 1);
    assert_eq!(limiter.wait_ms(), 120_000);
    // Still backing off: skipped at once, nothing sent.
    clock.advance(60_000);
    assert_eq!(
        lookup::resolve(&req, &opts, Some(&http), &limiter, &cache, &e.gfx),
        None
    );
    assert_eq!(http.times(MB), [0]);
    // A caller willing to wait that long waits (virtually) and succeeds.
    let patient = ArtOptions {
        max_wait_ms: 60_000,
        ..ArtOptions::default()
    };
    let found =
        lookup::resolve(&req, &patient, Some(&http), &limiter, &cache, &e.gfx).expect("art");
    assert_eq!(found.source, Source::Online);
    assert_eq!(http.times(MB), [0, 120_000]);
    assert_eq!(clock.slept(), [60_000]);
    assert_eq!(limiter.attempt(), 0);
}

#[test]
fn musicbrainz_requests_are_one_second_apart() {
    let e = env();
    let dir = TempDir::new("lookup-rate");
    let cache = Cache::new(dir.join("art"), 10_000_000);
    let clock = Arc::new(FakeClock::default());
    let limiter = limiter(&clock);
    let http = TimedHttp::new(&clock);
    http.mock.on(
        MB,
        200,
        &search_json("mbid-6", "Glass Orchard", "Ilse Corva"),
    );
    http.mock
        .on_with_headers(CAA, 200, &[], &png(&e.gfx, 10, 10, BLUE));
    let opts = ArtOptions::default();
    for album in ["Glass Orchard", "Low Tide Radio", "Signal Path"] {
        let found = lookup::resolve(
            &online_request(&dir, album, 10),
            &opts,
            Some(&http),
            &limiter,
            &cache,
            &e.gfx,
        );
        assert!(found.is_some(), "{album}");
    }
    // Searches are paced, Cover Art Archive downloads are not.
    assert_eq!(http.times(MB), [0, 1_000, 2_000]);
    assert_eq!(http.times(CAA), [0, 1_000, 2_000]);
    assert_eq!(clock.slept(), [1_000, 1_000]);
    // A cached album sends nothing and does not wait.
    let found = lookup::resolve(
        &online_request(&dir, "Glass Orchard", 10),
        &opts,
        Some(&http),
        &limiter,
        &cache,
        &e.gfx,
    )
    .expect("cached");
    assert!(found.from_cache);
    assert_eq!(http.times(MB).len(), 3);
    assert_eq!(clock.slept().len(), 2);
}

#[test]
fn rate_limiter_hands_out_consecutive_slots_to_concurrent_callers() {
    let clock = Arc::new(FakeClock::default());
    let limiter = RateLimiter::with_clock(1_000, clock.clone());
    assert_eq!(limiter.interval_ms(), 1_000);
    let mut slots: Vec<u64> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..5)
            .map(|_| scope.spawn(|| limiter.acquire(60_000).expect("slot")))
            .collect();
        workers.into_iter().map(|w| w.join().unwrap()).collect()
    });
    slots.sort();
    assert_eq!(slots, [0, 1_000, 2_000, 3_000, 4_000]);
    assert_eq!(clock.now_ms(), 4_000);
    // The next slot (5 s) is 1 s away: too far for a 500 ms budget.
    assert_eq!(limiter.acquire(500), None);
    assert_eq!(limiter.wait_ms(), 1_000);
    assert_eq!(limiter.acquire(1_000), Some(5_000));
    // Back-off pushes the next slot out and counts attempts.
    limiter.back_off(10);
    limiter.back_off(1);
    assert_eq!(limiter.attempt(), 2);
    assert_eq!(limiter.wait_ms(), 10_000);
    limiter.succeeded();
    assert_eq!(limiter.attempt(), 0);
    // The real-clock limiter for MusicBrainz is 1 request per second.
    assert_eq!(RateLimiter::musicbrainz().interval_ms(), 1_000);
}

#[test]
fn not_found_and_errors_cache_nothing() {
    let e = env();
    let dir = TempDir::new("lookup-miss");
    let cache = Cache::new(dir.join("art"), 10_000_000);
    let clock = Arc::new(FakeClock::default());
    let limiter = limiter(&clock);
    let opts = ArtOptions::default();
    // No good match.
    let mock = MockHttp::new();
    mock.on(
        MB,
        200,
        &scored_search_json("weak", 60, "Something Else", "Nobody"),
    );
    let req = online_request(&dir, "North Facing", 32);
    assert_eq!(
        lookup::resolve(&req, &opts, Some(&mock), &limiter, &cache, &e.gfx),
        None
    );
    assert_eq!(mock.request_count(), 1);
    // Release without a front cover.
    let mock = MockHttp::new();
    mock.on(
        MB,
        200,
        &search_json("mbid-7", "North Facing", "Ilse Corva"),
    );
    mock.on(CAA, 404, "Not Found");
    assert_eq!(
        lookup::resolve(&req, &opts, Some(&mock), &limiter, &cache, &e.gfx),
        None
    );
    assert_eq!(mock.request_count(), 2);
    // Transport failure.
    let mock = MockHttp::new();
    mock.on_error(MB, NetError::Timeout);
    assert_eq!(
        lookup::resolve(&req, &opts, Some(&mock), &limiter, &cache, &e.gfx),
        None
    );
    assert_eq!(limiter.attempt(), 0);
    assert!(cache.entries().is_empty());
}

#[test]
fn damaged_cache_entries_are_dropped() {
    let e = env();
    let dir = TempDir::new("lookup-damaged");
    let cache = Cache::new(dir.join("art"), 10_000_000);
    let clock = Arc::new(FakeClock::default());
    let req = online_request(&dir, "Paper Boats", 64);
    let damaged = entry(500, 0x55);
    cache.put(req.key(), 64, &damaged).expect("put");
    cache.put(req.key(), ONLINE_PX, &damaged).expect("put");
    assert_eq!(
        lookup::resolve(
            &req,
            &ArtOptions::default(),
            None,
            &limiter(&clock),
            &cache,
            &e.gfx
        ),
        None
    );
    assert!(cache.entries().is_empty());
}

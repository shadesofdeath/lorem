//! Phase 6 library service end to end (§10): a temporary database, a folder of
//! small tagged WAVs, the startup scan, searches, autoplaylist queries, play
//! counts and ratings — through the same `Library` handle the window uses.

use lorem::app::library::{LibEvent, Library};
use lorem::audio::fixtures::{write_wav_tagged, InfoTags, Pcm};
use lorem::library::tree::{Pick, View};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        let p = std::env::temp_dir().join(format!("lorem-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("temp dir");
        TempDir(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wav(
    dir: &Path,
    artist: &str,
    album: &str,
    genre: &str,
    year: u32,
    track: u32,
    title: &str,
) -> PathBuf {
    let d = dir.join(artist).join(album);
    std::fs::create_dir_all(&d).expect("dir");
    let p = d.join(format!("{track:02} {title}.wav"));
    let tags = InfoTags {
        title: title.into(),
        artist: artist.into(),
        album: album.into(),
        genre: genre.into(),
        date: year.to_string(),
        track,
    };
    write_wav_tagged(&p, 8000, 1, Pcm::I16, &vec![0.0; 800], &tags).expect("wav");
    p
}

/// A library handle with the events taken from it but not looked at yet.
struct Events {
    lib: Library,
    backlog: VecDeque<LibEvent>,
}

impl Events {
    fn new(lib: Library) -> Events {
        Events {
            lib,
            backlog: VecDeque::new(),
        }
    }

    /// Collects events until `done` returns true for one of them (or times out);
    /// later events stay for the next call.
    fn wait(&mut self, what: &str, mut done: impl FnMut(&LibEvent) -> bool) -> Vec<LibEvent> {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut seen = Vec::new();
        loop {
            self.backlog.extend(self.lib.take());
            while let Some(e) = self.backlog.pop_front() {
                let stop = done(&e);
                seen.push(e);
                if stop {
                    return seen;
                }
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: {seen:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn search(ev: &mut Events, seq: u64, q: &str) -> Vec<String> {
    ev.lib.search(seq, q, None);
    let ev = ev.wait(
        q,
        |e| matches!(e, LibEvent::Search { seq: s, .. } if *s == seq),
    );
    match ev.into_iter().last() {
        Some(LibEvent::Search { result, .. }) => {
            let mut titles: Vec<String> = result
                .expect("search")
                .into_iter()
                .map(|t| t.title)
                .collect();
            titles.sort();
            titles
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn scan_search_autoplaylist_and_statistics() {
    let home = TempDir::new("libsvc-home");
    let music = TempDir::new("libsvc-music");
    let a = wav(
        &music.0,
        "Northern Static",
        "Low Tide Radio",
        "Indie Rock",
        2019,
        1,
        "Harbour Lights",
    );
    wav(
        &music.0,
        "Northern Static",
        "Low Tide Radio",
        "Indie Rock",
        2019,
        2,
        "Static Bloom",
    );
    wav(
        &music.0,
        "Mara Velden",
        "Glass Orchard",
        "Jazz",
        2021,
        1,
        "Cold Fruit",
    );
    wav(
        &music.0,
        "Ömer Işık",
        "İstanbul Gece",
        "Jazz",
        2012,
        1,
        "Kıyı",
    );

    let db = home.0.join("library.db");
    let mut lib = Events::new(Library::start(&db, None));
    // Empty library: the startup scan has nothing to do.
    lib.wait("startup", |e| matches!(e, LibEvent::Changed));
    lib.lib.add_folder(&music.0);
    lib.wait(
        "folder list",
        |e| matches!(e, LibEvent::Folders(f) if f.len() == 1),
    );
    lib.wait("first scan", |e| matches!(e, LibEvent::Scanned(_)));

    assert_eq!(
        search(&mut lib, 1, "artist HAS static"),
        ["Harbour Lights", "Static Bloom"]
    );
    assert_eq!(
        search(&mut lib, 2, "genre IS jazz AND year GREATER 2015"),
        ["Cold Fruit"]
    );
    // Plain words search title/artist/album/genre; Turkish İ/ı fold (§10.3).
    assert_eq!(search(&mut lib, 3, "istanbul"), ["Kıyı"]);
    assert_eq!(search(&mut lib, 4, "KIYI"), ["Kıyı"]);
    assert_eq!(search(&mut lib, 5, "orchard"), ["Cold Fruit"]);

    // Layout B tree (§7.5): the groups of a view, then the tracks of a node.
    let tree = |lib: &mut Events, view: View| -> Vec<(Vec<String>, String, u32)> {
        lib.lib.tree(view);
        let ev = lib.wait(
            "tree",
            |e| matches!(e, LibEvent::Tree { view: v, .. } if *v == view),
        );
        match ev.into_iter().last() {
            Some(LibEvent::Tree { entries, .. }) => {
                let mut rows: Vec<_> = entries
                    .into_iter()
                    .map(|e| (e.path, e.detail, e.tracks))
                    .collect();
                rows.sort();
                rows
            }
            other => panic!("unexpected {other:?}"),
        }
    };
    let tree_tracks = |lib: &mut Events, seq: u64, pick: Pick| -> Vec<String> {
        lib.lib.tree_tracks(seq, pick);
        let ev = lib.wait(
            "tree tracks",
            |e| matches!(e, LibEvent::TreeTracks { seq: s, .. } if *s == seq),
        );
        match ev.into_iter().last() {
            Some(LibEvent::TreeTracks { tracks, .. }) => {
                tracks.into_iter().map(|t| t.title).collect()
            }
            other => panic!("unexpected {other:?}"),
        }
    };
    let s = |v: &str| v.to_string();
    assert_eq!(
        tree(&mut lib, View::ArtistAlbum),
        [
            (vec![s("Mara Velden"), s("Glass Orchard")], s("2021"), 1),
            (
                vec![s("Northern Static"), s("Low Tide Radio")],
                s("2019"),
                2
            ),
            (vec![s("Ömer Işık"), s("İstanbul Gece")], s("2012"), 1),
        ]
    );
    // Picks match the way nodes group (case and Turkish letters folded).
    assert_eq!(
        tree_tracks(
            &mut lib,
            11,
            Pick::Group(View::ArtistAlbum, vec![s("NORTHERN STATIC")])
        ),
        ["Harbour Lights", "Static Bloom"],
        "library order"
    );
    assert_eq!(
        tree_tracks(
            &mut lib,
            12,
            Pick::Group(View::GenreArtistAlbum, vec![s("jazz")])
        )
        .len(),
        2
    );
    assert_eq!(tree_tracks(&mut lib, 13, Pick::All).len(), 4);
    assert!(tree_tracks(&mut lib, 14, Pick::Radio).is_empty());
    // Folder view: library folder as stored, then the sub-folders.
    let folders = tree(&mut lib, View::Folder);
    assert_eq!(folders.len(), 3);
    let root = folders[0].0[0].clone();
    assert!(folders.iter().all(|(p, _, _)| p.len() == 3 && p[0] == root));
    assert_eq!(folders.iter().map(|(_, _, n)| n).sum::<u32>(), 4);
    assert_eq!(
        tree_tracks(
            &mut lib,
            15,
            Pick::Group(View::Folder, vec![root, s("Mara Velden")])
        ),
        ["Cold Fruit"]
    );

    // Autoplaylist query with a sort field.
    lib.lib.autoplaylist(7, "genre IS jazz", "year desc");
    let ev = lib.wait("autoplaylist", |e| {
        matches!(e, LibEvent::Auto { playlist: 7, .. })
    });
    match ev.into_iter().last() {
        Some(LibEvent::Auto { result, .. }) => {
            let titles: Vec<String> = result.expect("auto").into_iter().map(|t| t.title).collect();
            assert_eq!(titles, ["Cold Fruit", "Kıyı"], "year desc");
        }
        other => panic!("unexpected {other:?}"),
    }
    lib.lib.autoplaylist(8, "genre IS", "");
    let ev = lib.wait("bad autoplaylist", |e| {
        matches!(e, LibEvent::Auto { playlist: 8, .. })
    });
    assert!(matches!(
        ev.last(),
        Some(LibEvent::Auto { result: Err(_), .. })
    ));

    // Play counts and ratings live in the stats table, keyed by path#subsong.
    let key = format!("{}#0", a.display());
    lib.lib.record_play(key.clone(), 1_750_000_000);
    lib.lib.record_play(key.clone(), 1_750_000_100);
    lib.lib.set_rating(vec![key.clone()], 4);
    lib.lib.request_stats(vec![key.clone()]);
    let ev = lib.wait("stats", |e| matches!(e, LibEvent::Stats(_)));
    match ev.into_iter().last() {
        Some(LibEvent::Stats(m)) => {
            let s = m.get(&key).copied().expect("stats for the track");
            assert_eq!(s.play_count, 2);
            assert_eq!(s.first_played, 1_750_000_000);
            assert_eq!(s.last_played, 1_750_000_100);
            assert_eq!(s.rating, 4);
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(
        search(&mut lib, 9, "playcount GREATER 1 AND rating IS 4"),
        ["Harbour Lights"]
    );

    lib.lib.request_counts();
    let ev = lib.wait("counts", |e| matches!(e, LibEvent::Counts(..)));
    assert!(matches!(ev.last(), Some(LibEvent::Counts(4, 3))), "{ev:?}");
    drop(lib);
    // The writer closes last and folds the write-ahead log into the file.
    assert!(!db.with_extension("db-wal").exists(), "log left behind");

    // Statistics survive a restart and a rescan.
    let mut lib = Events::new(Library::start(&db, None));
    lib.wait("rescan", |e| matches!(e, LibEvent::Scanned(_)));
    assert_eq!(search(&mut lib, 1, "rating GREATER 3"), ["Harbour Lights"]);
}

#[test]
fn watched_folders_pick_up_new_renamed_and_deleted_files() {
    let home = TempDir::new("libwatch-home");
    let music = TempDir::new("libwatch-music");
    wav(
        &music.0,
        "Northern Static",
        "Low Tide Radio",
        "Indie Rock",
        2019,
        1,
        "Harbour Lights",
    );
    let db = home.0.join("library.db");
    let mut lib = Events::new(Library::start(&db, None));
    lib.wait("startup", |e| matches!(e, LibEvent::Changed));
    lib.lib.add_folder(&music.0);
    lib.wait("first scan", |e| matches!(e, LibEvent::Scanned(_)));
    assert_eq!(search(&mut lib, 1, "harbour"), ["Harbour Lights"]);

    // A new album folder appears while the library runs (watcher: 2 s quiet time).
    let new = wav(
        &music.0,
        "Mara Velden",
        "Glass Orchard",
        "Jazz",
        2021,
        1,
        "Cold Fruit",
    );
    lib.wait("watcher batch", |e| matches!(e, LibEvent::Scanned(_)));
    assert_eq!(search(&mut lib, 2, "cold fruit"), ["Cold Fruit"]);

    // Renamed: same row, new path; deleted: gone from searches.
    let renamed = new.with_file_name("01 Cold Fruit (2021 mix).wav");
    std::fs::rename(&new, &renamed).expect("rename");
    lib.wait("rename batch", |e| matches!(e, LibEvent::Scanned(_)));
    assert_eq!(search(&mut lib, 3, "cold fruit"), ["Cold Fruit"]);
    assert_eq!(search(&mut lib, 4, "path HAS mix"), ["Cold Fruit"]);
    std::fs::remove_file(&renamed).expect("delete");
    lib.wait("delete batch", |e| matches!(e, LibEvent::Scanned(_)));
    assert!(search(&mut lib, 5, "cold fruit").is_empty());
}

/// The folders of a `LibEvent::Folders` report, as (lower-case path, watch).
fn folder_report(ev: &[LibEvent]) -> Vec<(String, bool)> {
    match ev.last() {
        Some(LibEvent::Folders(f)) => {
            let mut v: Vec<(String, bool)> =
                f.iter().map(|f| (f.path.to_lowercase(), f.watch)).collect();
            v.sort();
            v
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn folders_listed_in_config_toml_are_added_once_and_never_removed() {
    let home = TempDir::new("liblisted-home");
    let a = TempDir::new("liblisted-a");
    let b = TempDir::new("liblisted-b");
    let c = TempDir::new("liblisted-c");
    wav(
        &a.0,
        "Northern Static",
        "Low Tide Radio",
        "Indie Rock",
        2019,
        1,
        "Harbour Lights",
    );
    wav(
        &b.0,
        "Mara Velden",
        "Glass Orchard",
        "Jazz",
        2021,
        1,
        "Cold Fruit",
    );
    wav(
        &c.0,
        "Ilse Corva",
        "Paper Satellites",
        "Electronic",
        2023,
        1,
        "Apogee",
    );
    let db = home.0.join("library.db");
    let lower = |d: &TempDir| d.0.to_string_lossy().to_lowercase();

    // A folder added in Preferences (watched).
    let mut lib = Events::new(Library::start(&db, None));
    lib.wait("startup", |e| matches!(e, LibEvent::Changed));
    lib.lib.add_folder(&a.0);
    lib.wait("first scan", |e| matches!(e, LibEvent::Scanned(_)));
    drop(lib);

    // config.toml lists it again in another spelling, and B by hand
    // (`watch = false`): B is added, A keeps its watch flag, and the first
    // folder report already has both.
    let a_again = a.0.to_string_lossy().to_uppercase() + "\\";
    let b_by_hand = b.0.to_string_lossy().replace('\\', "/") + "/";
    let mut lib = Events::new(Library::start_with_folders(
        &db,
        None,
        vec![a_again, b_by_hand],
        false,
    ));
    let ev = lib.wait("folders", |e| matches!(e, LibEvent::Folders(_)));
    let mut want = vec![(lower(&a), true), (lower(&b), false)];
    want.sort();
    assert_eq!(folder_report(&ev), want);
    lib.wait("startup scan", |e| matches!(e, LibEvent::Scanned(_)));
    assert_eq!(search(&mut lib, 1, "cold fruit"), ["Cold Fruit"]);
    assert_eq!(search(&mut lib, 2, "harbour"), ["Harbour Lights"]);

    // Listed while running (config.toml edited): read at once.
    lib.lib
        .add_listed_folders(vec![c.0.to_string_lossy().into_owned()], true);
    lib.wait("listed scan", |e| matches!(e, LibEvent::Scanned(_)));
    assert_eq!(search(&mut lib, 3, "apogee"), ["Apogee"]);
    drop(lib);

    // Left out of config.toml (or the file reset): every folder stays.
    let mut lib = Events::new(Library::start_with_folders(&db, None, Vec::new(), true));
    let ev = lib.wait("folders", |e| matches!(e, LibEvent::Folders(_)));
    let mut want = vec![(lower(&a), true), (lower(&b), false), (lower(&c), true)];
    want.sort();
    assert_eq!(folder_report(&ev), want);
}

#[test]
fn written_tags_update_library_records() {
    let home = TempDir::new("libsvc-tags-home");
    let music = TempDir::new("libsvc-tags-music");
    let outside = TempDir::new("libsvc-tags-outside");
    let a = wav(
        &music.0,
        "Northern Static",
        "Low Tide Radio",
        "Indie Rock",
        2019,
        3,
        "Paper Boats",
    );
    let b = wav(&outside.0, "Nobody", "Elsewhere", "Pop", 2000, 1, "Stray");
    let db = home.0.join("library.db");
    let mut lib = Events::new(Library::start(&db, None));
    lib.wait("startup", |e| matches!(e, LibEvent::Changed));
    lib.lib.add_folder(&music.0);
    lib.wait("first scan", |e| matches!(e, LibEvent::Scanned(_)));
    assert_eq!(search(&mut lib, 1, "title HAS paper"), ["Paper Boats"]);
    lib.lib
        .record_play(format!("{}#0", a.to_string_lossy()), 1_700_000_000);
    // The tag writer read the files again; the library takes the new tags of
    // its own file even though its size and time did not change.
    let mut info = lorem::tags::read::read(&a).expect("read");
    info.title = "Paper Boats (Remastered)".into();
    info.genre = "Dream Pop; Indie Rock".into();
    let mut stray = lorem::tags::read::read(&b).expect("read");
    stray.title = "Stray (Edit)".into();
    lib.lib.tags_written(vec![info, stray]);
    lib.wait("tag update", |e| matches!(e, LibEvent::Changed));
    assert_eq!(
        search(&mut lib, 2, "title HAS remastered"),
        ["Paper Boats (Remastered)"]
    );
    assert_eq!(
        search(&mut lib, 3, "genre IS \"dream pop\""),
        ["Paper Boats (Remastered)"]
    );
    // Files outside the library folders are not added.
    assert!(search(&mut lib, 4, "title HAS stray").is_empty());
    // Statistics stay with the record.
    lib.lib
        .request_stats(vec![format!("{}#0", a.to_string_lossy())]);
    let ev = lib.wait("stats", |e| matches!(e, LibEvent::Stats(_)));
    match ev.into_iter().last() {
        Some(LibEvent::Stats(m)) => {
            let s = m.values().next().expect("stats row");
            assert_eq!(s.play_count, 1);
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// Faz 47: external tags reach the stored rows (queries, the tree), stay
/// through rescans and a restart, and once removed the file's own tags show
/// again.
#[test]
fn external_tags_survive_rescans_and_restarts() {
    use lorem::library::external::Overlay;
    let home = TempDir::new("libsvc-ext-home");
    let music = TempDir::new("libsvc-ext-music");
    let a = wav(
        &music.0,
        "Northern Static",
        "Low Tide Radio",
        "Indie Rock",
        2019,
        3,
        "Paper Boats",
    );
    let db = home.0.join("library.db");
    let path = a.to_string_lossy().into_owned();
    let mut overlay = Overlay::new();
    overlay.insert("Genre".into(), vec!["Ambient".into()]);
    overlay.insert("Title".into(), vec!["Paper Boats (Library)".into()]);
    {
        let mut lib = Events::new(Library::start(&db, None));
        lib.wait("startup", |e| matches!(e, LibEvent::Changed));
        lib.lib.add_folder(&music.0);
        lib.wait("first scan", |e| matches!(e, LibEvent::Scanned(_)));
        lib.wait("scan done", |e| matches!(e, LibEvent::Changed));
        // Keyed without case: the stored row is found all the same.
        lib.lib
            .set_external(vec![(path.to_uppercase(), 0, overlay.clone())]);
        lib.wait("external", |e| matches!(e, LibEvent::Changed));
        assert_eq!(
            search(&mut lib, 1, "genre IS ambient"),
            ["Paper Boats (Library)"]
        );
        lib.lib.rescan();
        lib.wait("rescan", |e| matches!(e, LibEvent::Scanned(_)));
        assert_eq!(
            search(&mut lib, 2, "genre IS ambient"),
            ["Paper Boats (Library)"]
        );
        assert!(search(&mut lib, 3, "genre IS \"indie rock\"").is_empty());
    }
    // A restart: the list comes first, then the scan keeps the values.
    let mut lib = Events::new(Library::start(&db, None));
    let ev = lib.wait("external list", |e| matches!(e, LibEvent::External(_)));
    let Some(LibEvent::External(list)) = ev.into_iter().last() else {
        panic!("no external list");
    };
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].1, 0);
    assert_eq!(list[0].2, overlay);
    lib.wait("startup scan", |e| matches!(e, LibEvent::Scanned(_)));
    lib.wait("scan done", |e| matches!(e, LibEvent::Changed));
    assert_eq!(
        search(&mut lib, 4, "genre IS ambient"),
        ["Paper Boats (Library)"]
    );
    // Removed: the row is made from the file again.
    lib.lib.set_external(vec![(path, 0, Overlay::new())]);
    lib.wait("cleared", |e| matches!(e, LibEvent::Changed));
    assert!(search(&mut lib, 5, "genre IS ambient").is_empty());
    assert_eq!(
        search(&mut lib, 6, "genre IS \"indie rock\""),
        ["Paper Boats"]
    );
}

#[test]
fn organizer_moves_keep_rows_statistics_and_watching() {
    use lorem::library::organize::{self, ExecOptions, Mode, Options};
    use std::sync::atomic::AtomicBool;
    let home = TempDir::new("liborg-home");
    let music = TempDir::new("liborg-music");
    let a = wav(
        &music.0,
        "Northern Static",
        "Low Tide Radio",
        "Indie Rock",
        2019,
        1,
        "Harbour Lights",
    );
    let b = wav(
        &music.0,
        "Mara Velden",
        "Glass Orchard",
        "Jazz",
        2021,
        1,
        "Cold Fruit",
    );
    let db = home.0.join("library.db");
    let mut lib = Events::new(Library::start(&db, None));
    lib.wait("startup", |e| matches!(e, LibEvent::Changed));
    lib.lib.add_folder(&music.0);
    lib.wait("first scan", |e| matches!(e, LibEvent::Scanned(_)));
    lib.lib
        .record_play(format!("{}#0", a.to_string_lossy()), 1_700_000_000);

    // The window pauses the watcher before it moves anything.
    let ack = lib.lib.pause_watch().expect("library running");
    ack.recv_timeout(Duration::from_secs(20))
        .expect("watcher paused");
    let tracks: Vec<_> = [&a, &b]
        .iter()
        .map(|p| lorem::tags::read::read(p).expect("read"))
        .collect();
    let plan = organize::plan(
        &tracks,
        &Options {
            mode: Mode::Move,
            root: music.0.join("Sorted"),
            template: r"%artist%\%title%".into(),
            ..Options::default()
        },
    )
    .expect("plan");
    assert_eq!(plan.ready(), 2);
    let journals = home.0.join("organize");
    let report = organize::execute(
        &plan,
        &journals,
        &ExecOptions {
            remove_empty_folders: true,
            keep: vec![music.0.clone()],
        },
        &AtomicBool::new(false),
        &mut |_| {},
    )
    .expect("execute");
    assert_eq!(report.done(), 2, "{report:?}");
    let moved_a = music
        .0
        .join("Sorted")
        .join("Northern Static")
        .join("Harbour Lights.wav");
    assert!(moved_a.exists());
    lib.lib.organized(
        report.steps.clone(),
        Some(report.journal.clone()),
        None,
        false,
    );
    // Same rows at the new paths (an earlier Changed may still be queued, so the
    // search is asked until the writer got there); the play count went along.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut seq = 100;
    loop {
        seq += 1;
        let found = search(&mut lib, seq, "path HAS sorted");
        if found == ["Cold Fruit", "Harbour Lights"] {
            break;
        }
        assert!(Instant::now() < deadline, "rows did not move: {found:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    lib.lib
        .request_stats(vec![format!("{}#0", moved_a.to_string_lossy())]);
    let ev = lib.wait("stats", |e| matches!(e, LibEvent::Stats(_)));
    match ev.into_iter().last() {
        Some(LibEvent::Stats(m)) => {
            let s = m.values().next().expect("stats row");
            assert_eq!(s.play_count, 1);
        }
        other => panic!("unexpected {other:?}"),
    }
    // Closing the window keeps the result: the journal goes.
    lib.lib.settle(report.journal.clone());
    let deadline = Instant::now() + Duration::from_secs(20);
    while report.journal.exists() {
        assert!(Instant::now() < deadline, "journal kept");
        std::thread::sleep(Duration::from_millis(10));
    }
    // Watching resumed: a new file is picked up.
    wav(
        &music.0,
        "Northern Static",
        "Low Tide Radio",
        "Indie Rock",
        2019,
        2,
        "Static Bloom",
    );
    lib.wait("watcher batch", |e| matches!(e, LibEvent::Scanned(_)));
    assert_eq!(search(&mut lib, 2, "static bloom"), ["Static Bloom"]);
}

//! The file organizer (Faz 22 preparation) on real folders under the temp folder:
//! plans (templates, CUE images, side and folder files, collisions, rename in place,
//! long paths, Unicode names, case-only renames), runs (move, copy, rename, empty
//! folder cleanup, cancel, undo, recovery of interrupted runs from the journal) and
//! the library update (rows, play counts and ratings follow the files). Nothing
//! touches the user profile, the network or an audio device.

use lorem::library::db::Db;
use lorem::library::organize::{
    execute, journals, library_updated, plan, read_journal, settle, undo, Event, ExecOptions,
    Existing, Failure, Left, Mode, Note, Options, Outcome, Plan, PlanError, Renames, Report,
    Rewrite, Role, RunState, Skip, UndoReport, Unplaced,
};
use lorem::library::track::TrackInfo;
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// A temporary folder, removed on drop.
struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("lorem-organize-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        Temp(dir)
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    /// Writes a file, making its folders.
    fn file(&self, rel: &str, content: &[u8]) -> PathBuf {
        let p = self.p(rel);
        fs::create_dir_all(p.parent().expect("parent")).expect("folders");
        fs::write(&p, content).expect("write");
        p
    }

    fn journal(&self) -> PathBuf {
        self.p("journal")
    }

    /// `p` relative to this folder (compared without case: the planner spells
    /// existing folders as the disk does).
    fn rel(&self, p: &Path) -> String {
        let base = self.0.to_string_lossy();
        let s = p.to_string_lossy();
        assert!(
            s.to_lowercase().starts_with(&base.to_lowercase()),
            "{s} is not below {base}"
        );
        s.get(base.len()..)
            .unwrap_or_default()
            .trim_start_matches('\\')
            .to_owned()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Every file below `dir`, relative, sorted.
fn files(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                let rel = p.strip_prefix(dir).expect("below");
                out.push(rel.to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

fn track(path: &Path, artist: &str, album: &str, n: u32, title: &str) -> TrackInfo {
    TrackInfo {
        path: path.to_string_lossy().into_owned(),
        artist: artist.into(),
        album: album.into(),
        track_no: n,
        title: title.into(),
        ..TrackInfo::default()
    }
}

fn opts(mode: Mode, root: &Path) -> Options {
    Options {
        mode,
        root: root.to_path_buf(),
        ..Options::default()
    }
}

fn run(plan: &Plan, journal: &Path) -> Report {
    let report = execute(
        plan,
        journal,
        &ExecOptions::default(),
        &AtomicBool::new(false),
        &mut |_| {},
    )
    .expect("journal");
    assert_eq!(report.journal_failure, None);
    report
}

fn undo_all(journal: &Path) -> UndoReport {
    undo(journal, &AtomicBool::new(false), &mut |_| {}).expect("undo")
}

fn text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// (role, from, to) of every op, relative.
fn shown(t: &Temp, p: &Plan) -> Vec<(Role, String, String)> {
    p.ops
        .iter()
        .map(|o| (o.role, t.rel(&o.from), t.rel(&o.to)))
        .collect()
}

const IMAGE_SHEET: &str = "REM DATE 2019\r\nPERFORMER \"Northern Static\"\r\nTITLE \"Low Tide Radio\"\r\nFILE \"CDImage.flac\" WAVE\r\n  TRACK 01 AUDIO\r\n    TITLE \"One\"\r\n    INDEX 01 00:00:00\r\n  TRACK 02 AUDIO\r\n    TITLE \"Two\"\r\n    INDEX 01 03:00:00\r\n";

const TWO_FILES: &str = "FILE \"01.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\nFILE \"02.flac\" WAVE\n  TRACK 02 AUDIO\n    INDEX 01 00:00:00\n";

const TWO_IMAGES: &str = "FILE \"x.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    INDEX 01 01:00:00\nFILE \"y.flac\" WAVE\n  TRACK 03 AUDIO\n    INDEX 01 00:00:00\n  TRACK 04 AUDIO\n    INDEX 01 01:00:00\n";

#[test]
fn template_paths_carry_side_files_and_folder_files() {
    let t = Temp::new("basic");
    let a = t.file(r"in\Album\01.flac", b"one");
    t.file(r"in\Album\01.lrc", b"[00:01.00]la");
    let b = t.file(r"in\Album\02.flac", b"two!");
    t.file(r"in\Album\cover.jpg", b"jpg");
    t.file(r"in\Album\rip.log", b"log");
    t.file(r"in\Album\notes.doc", b"doc");
    let tracks = vec![
        track(&a, "Northern Static", "Low Tide Radio", 1, "Harbour Lights"),
        track(&b, "Northern Static", "Low Tide Radio", 2, "Second Wind"),
    ];
    let p = plan(&tracks, &opts(Mode::Move, &t.p("out"))).expect("plan");
    let dest = r"out\Northern Static\Low Tide Radio";
    assert_eq!(
        shown(&t, &p),
        vec![
            (
                Role::Audio,
                r"in\Album\01.flac".into(),
                format!(r"{dest}\01 Harbour Lights.flac")
            ),
            (
                Role::Side,
                r"in\Album\01.lrc".into(),
                format!(r"{dest}\01 Harbour Lights.lrc")
            ),
            (
                Role::Audio,
                r"in\Album\02.flac".into(),
                format!(r"{dest}\02 Second Wind.flac")
            ),
            (
                Role::Folder,
                r"in\Album\cover.jpg".into(),
                format!(r"{dest}\cover.jpg")
            ),
            (
                Role::Folder,
                r"in\Album\rip.log".into(),
                format!(r"{dest}\rip.log")
            ),
        ]
    );
    assert_eq!(p.ops[0].tracks, vec![0]);
    assert_eq!(p.ops[1].owners, vec![0]);
    assert_eq!(p.ops[3].owners, vec![0, 2]);
    assert_eq!(p.order, vec![0, 1, 2, 3, 4]);
    assert_eq!(p.ready(), 5);
    assert_eq!(p.bytes(), 3 + 12 + 4 + 3 + 3);
    assert!(p.unplaced.is_empty() && p.left.is_empty());

    let mut progress = (0, 0);
    let mut started = Vec::new();
    let report = execute(
        &p,
        &t.journal(),
        &ExecOptions {
            remove_empty_folders: true,
            keep: vec![t.p("in")],
        },
        &AtomicBool::new(false),
        &mut |e| match e {
            Event::Bytes { done, total } => progress = (done, total),
            Event::Started { op } => started.push(op),
            Event::Finished { .. } => {}
        },
    )
    .expect("run");
    assert_eq!(report.done(), 5);
    assert!(report.failures().is_empty());
    assert_eq!(started, p.order);
    assert_eq!(progress, (p.bytes(), p.bytes()));
    assert_eq!(report.bytes, p.bytes());
    assert_eq!(
        files(&t.p("out")),
        vec![
            r"Northern Static\Low Tide Radio\01 Harbour Lights.flac",
            r"Northern Static\Low Tide Radio\01 Harbour Lights.lrc",
            r"Northern Static\Low Tide Radio\02 Second Wind.flac",
            r"Northern Static\Low Tide Radio\cover.jpg",
            r"Northern Static\Low Tide Radio\rip.log",
        ]
    );
    // The file nobody moves keeps its folder.
    assert_eq!(files(&t.p("in")), vec![r"Album\notes.doc"]);
    assert!(report.removed_folders.is_empty());
    assert_eq!(
        fs::read(t.p(r"out\Northern Static\Low Tide Radio\01 Harbour Lights.flac")).expect("read"),
        b"one"
    );
    assert_eq!(report.moved, p.moves());
    assert_eq!(report.steps, report.moved, "no cycle, no parking");
    let info = read_journal(&report.journal).expect("journal");
    assert_eq!(
        (
            info.state,
            info.mode,
            info.ops,
            info.done,
            info.library_updated
        ),
        (RunState::Completed, Mode::Move, 5, 5, false)
    );
    library_updated(&report.journal).expect("library");
    let settled = settle(&report.journal).expect("settle");
    assert!(settled.steps.is_empty() && settled.problems.is_empty());
    assert!(!report.journal.exists());
}

#[test]
fn cue_images_move_as_one_file_with_their_sheet_rewritten() {
    let t = Temp::new("cue");
    let image = t.file(r"in\Rip\CDImage.flac", b"image-bytes");
    let sheet = t.file(r"in\Rip\CDImage.cue", IMAGE_SHEET.as_bytes());
    let tracks: Vec<TrackInfo> = [(1, "One"), (2, "Two")]
        .iter()
        .map(|&(n, title)| TrackInfo {
            subsong: n,
            ..track(&image, "Northern Static", "Low Tide Radio", n, title)
        })
        .collect();
    let p = plan(&tracks, &opts(Mode::Move, &t.p("out"))).expect("plan");
    let dest = r"out\Northern Static\Low Tide Radio";
    assert_eq!(
        shown(&t, &p),
        vec![
            (
                Role::Audio,
                r"in\Rip\CDImage.flac".into(),
                format!(r"{dest}\Low Tide Radio.flac")
            ),
            (
                Role::Side,
                r"in\Rip\CDImage.cue".into(),
                format!(r"{dest}\Low Tide Radio.cue")
            ),
        ]
    );
    assert_eq!(p.ops[0].tracks, vec![0, 1]);
    assert_eq!(p.ops[1].rewrite, Some(Rewrite::Cue));
    assert_eq!(
        p.ops[1].refs,
        vec![("CDImage.flac".to_owned(), "Low Tide Radio.flac".to_owned())]
    );
    let report = run(&p, &t.journal());
    assert_eq!(report.done(), 2);
    let new_sheet = p.ops[1].to.clone();
    let written = fs::read_to_string(&new_sheet).expect("sheet");
    assert_eq!(
        written,
        IMAGE_SHEET.replace("FILE \"CDImage.flac\"", "FILE \"Low Tide Radio.flac\"")
    );
    let parsed = lorem::tags::cue::read_sheet(&new_sheet).expect("parse");
    let resolved =
        lorem::tags::cue::resolve_file(new_sheet.parent().expect("folder"), &parsed.files[0].path)
            .expect("image found");
    assert_eq!(
        text(&resolved).to_lowercase(),
        text(&p.ops[0].to).to_lowercase()
    );
    // Undo after the library was updated: the old sheet byte for byte, steps back.
    library_updated(&report.journal).expect("library");
    let u = undo_all(&report.journal);
    assert!(u.problems.is_empty(), "{:?}", u.problems);
    assert_eq!(u.restored, 2);
    assert_eq!(fs::read_to_string(&sheet).expect("sheet"), IMAGE_SHEET);
    assert_eq!(fs::read(&image).expect("image"), b"image-bytes");
    assert_eq!(u.steps, vec![(text(&p.ops[0].to), text(&image))]);
    assert!(!t.p("out").exists(), "the folders the run made are gone");
    assert!(!report.journal.exists());
}

#[test]
fn shared_sheets_follow_their_files_or_keep_split_images_in_place() {
    let t = Temp::new("sheets");
    // Per-track files described by one sheet: it follows, its FILE lines renamed.
    let a = t.file(r"in\Two\01.flac", b"a");
    let b = t.file(r"in\Two\02.flac", b"bb");
    t.file(r"in\Two\album.cue", TWO_FILES.as_bytes());
    // Two images split by one sheet but going to different folders: they stay.
    let x = t.file(r"in\Split\x.flac", b"x");
    let y = t.file(r"in\Split\y.flac", b"y");
    t.file(r"in\Split\both.cue", TWO_IMAGES.as_bytes());
    // Plain files going apart: they go, the sheet stays behind.
    let m1 = t.file(r"in\Mixed\01.flac", b"m1");
    let m2 = t.file(r"in\Mixed\02.flac", b"m2");
    t.file(r"in\Mixed\mixed.cue", TWO_FILES.as_bytes());
    let tracks = vec![
        track(&a, "A", "Duo", 1, "First"),
        track(&b, "A", "Duo", 2, "Second"),
        TrackInfo {
            subsong: 1,
            ..track(&x, "X", "Left", 1, "L1")
        },
        TrackInfo {
            subsong: 3,
            ..track(&y, "Y", "Right", 1, "R1")
        },
        track(&m1, "M", "One", 1, "m1"),
        track(&m2, "M", "Two", 1, "m2"),
    ];
    let p = plan(&tracks, &opts(Mode::Move, &t.p("out"))).expect("plan");
    let sheet = p
        .ops
        .iter()
        .find(|o| o.role == Role::Sheet)
        .expect("sheet op");
    assert_eq!(t.rel(&sheet.to), r"out\A\Duo\album.cue");
    assert_eq!(sheet.rewrite, Some(Rewrite::Cue));
    assert_eq!(
        sheet.refs,
        vec![
            ("01.flac".to_owned(), "01 First.flac".to_owned()),
            ("02.flac".to_owned(), "02 Second.flac".to_owned())
        ]
    );
    assert_eq!(sheet.owners.len(), 2);
    for img in [&x, &y] {
        let op = p.ops.iter().find(|o| o.from == *img).expect("image op");
        assert_eq!(op.skip, Some(Skip::SheetStays));
    }
    assert_eq!(p.left, vec![(t.p(r"in\Mixed\mixed.cue"), Left::SheetSplit)]);
    let report = run(&p, &t.journal());
    assert!(report.failures().is_empty());
    let written = fs::read_to_string(t.p(r"out\A\Duo\album.cue")).expect("sheet");
    assert!(written.contains("FILE \"01 First.flac\" WAVE\n"));
    assert!(written.contains("FILE \"02 Second.flac\" WAVE\n"));
    assert_eq!(
        files(&t.p("in")),
        vec![
            r"Mixed\mixed.cue",
            r"Split\both.cue",
            r"Split\x.flac",
            r"Split\y.flac"
        ]
    );
}

#[test]
fn collisions_are_numbered_and_existing_files_follow_the_policy() {
    let t = Temp::new("collide");
    let a = t.file(r"in\a.mp3", b"first");
    let b = t.file(r"in\b.mp3", b"second");
    let tracks = vec![
        track(&a, "Band", "Same", 1, "Song"),
        track(&b, "Band", "Same", 1, "Song"),
    ];
    let root = t.p("out");
    let p = plan(&tracks, &opts(Mode::Copy, &root)).expect("plan");
    assert_eq!(t.rel(&p.ops[0].to), r"out\Band\Same\01 Song.mp3");
    assert!(p.ops[0].notes.is_empty());
    assert_eq!(t.rel(&p.ops[1].to), r"out\Band\Same\01 Song (2).mp3");
    assert!(p.ops[1].has(Note::Numbered));

    // A destination that exists: skipped, numbered or replaced.
    let existing = t.file(r"out\Band\Same\01 Song.mp3", b"old");
    let one = &tracks[..1];
    let skipped = plan(one, &opts(Mode::Copy, &root)).expect("plan");
    assert_eq!(skipped.ops[0].skip, Some(Skip::Exists));
    let both = Options {
        existing: Existing::KeepBoth,
        ..opts(Mode::Copy, &root)
    };
    let both = plan(one, &both).expect("plan");
    assert_eq!(t.rel(&both.ops[0].to), r"out\Band\Same\01 Song (2).mp3");
    assert!(both.ops[0].has(Note::KeptBoth));
    let over = Options {
        existing: Existing::Overwrite,
        ..opts(Mode::Move, &root)
    };
    let over_plan = plan(one, &over).expect("plan");
    assert!(over_plan.ops[0].has(Note::Overwrites));
    let report = run(&over_plan, &t.journal());
    assert_eq!(report.done(), 1);
    assert_eq!(fs::read(&existing).expect("read"), b"first");
    // The replaced file waits aside until settled: undo brings it back.
    let u = undo_all(&report.journal);
    assert!(u.problems.is_empty(), "{:?}", u.problems);
    assert_eq!(fs::read(&existing).expect("read"), b"old");
    assert_eq!(fs::read(&a).expect("read"), b"first");
    // Settled, the replaced file is gone for good and nothing temporary is left.
    let report = run(&plan(one, &over).expect("plan"), &t.journal());
    assert_eq!(report.done(), 1);
    settle(&report.journal).expect("settle");
    assert_eq!(files(&root), vec![r"Band\Same\01 Song.mp3"]);
    assert_eq!(fs::read(&existing).expect("read"), b"first");

    // A file that appears after planning is never replaced.
    let late = plan(&tracks[1..], &opts(Mode::Move, &t.p("late"))).expect("plan");
    let intruder = t.file(r"late\Band\Same\01 Song.mp3", b"late");
    let report = run(&late, &t.journal());
    assert_eq!(report.outcomes[0], Outcome::Failed(Failure::Occupied));
    assert_eq!(fs::read(&b).expect("read"), b"second");
    assert_eq!(fs::read(&intruder).expect("read"), b"late");
    assert!(report.moved.is_empty() && report.steps.is_empty());
}

#[test]
fn rename_mode_keeps_folders_and_skips_files_already_named() {
    let t = Temp::new("rename");
    let a = t.file(r"lib\A\track1.mp3", b"1");
    t.file(r"lib\A\track1.lrc", b"lrc");
    t.file(r"lib\A\cover.jpg", b"jpg");
    let b = t.file(r"lib\B\02 Two.mp3", b"2");
    let tracks = vec![
        track(&a, "Art", "Alb", 1, "One"),
        track(&b, "Art", "Alb", 2, "Two"),
    ];
    let rename = Options {
        mode: Mode::Rename,
        ..Options::default()
    };
    let p = plan(&tracks, &rename).expect("plan");
    // The default template has folders: only its last component names the file.
    assert_eq!(
        shown(&t, &p),
        vec![
            (
                Role::Audio,
                r"lib\A\track1.mp3".into(),
                r"lib\A\01 One.mp3".into()
            ),
            (
                Role::Side,
                r"lib\A\track1.lrc".into(),
                r"lib\A\01 One.lrc".into()
            ),
            (
                Role::Audio,
                r"lib\B\02 Two.mp3".into(),
                r"lib\B\02 Two.mp3".into()
            ),
        ]
    );
    assert_eq!(p.ops[2].skip, Some(Skip::InPlace));
    let report = run(&p, &t.journal());
    assert_eq!(report.done(), 2);
    assert_eq!(report.outcomes[2], Outcome::Skipped(Skip::InPlace));
    assert_eq!(
        files(&t.p("lib")),
        vec![
            r"A\01 One.lrc",
            r"A\01 One.mp3",
            r"A\cover.jpg",
            r"B\02 Two.mp3"
        ]
    );
}

#[test]
fn copies_keep_sources_and_times_and_moves_remove_emptied_folders() {
    let t = Temp::new("copymove");
    let a = t.file(r"lib\Artist\Album\01.flac", &[7u8; 3000]);
    t.file(r"lib\Artist\Album\folder.jpg", b"jpg");
    let tracks = vec![track(&a, "Artist", "Album", 1, "Intro")];
    let p = plan(&tracks, &opts(Mode::Copy, &t.p("copy"))).expect("plan");
    let report = run(&p, &t.journal());
    assert_eq!(report.done(), 2);
    let copy = t.p(r"copy\Artist\Album\01 Intro.flac");
    assert_eq!(fs::read(&copy).expect("copy"), vec![7u8; 3000]);
    assert_eq!(fs::read(&a).expect("source"), vec![7u8; 3000]);
    let modified = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).expect("time");
    assert_eq!(modified(&a), modified(&copy));
    assert!(report.steps.is_empty(), "sources stay: no library renames");
    assert_eq!(report.moved, vec![(text(&a), text(&p.ops[0].to))]);
    let u = undo_all(&report.journal);
    assert!(u.problems.is_empty(), "{:?}", u.problems);
    assert_eq!(u.restored, 2);
    assert!(!t.p("copy").exists());

    // Moving into a folder below the library folder: the emptied folders go, the
    // library folder stays.
    let p = plan(&tracks, &opts(Mode::Move, &t.p(r"lib\Sorted"))).expect("plan");
    let report = execute(
        &p,
        &t.journal(),
        &ExecOptions {
            remove_empty_folders: true,
            keep: vec![t.p("lib")],
        },
        &AtomicBool::new(false),
        &mut |_| {},
    )
    .expect("run");
    assert_eq!(report.done(), 2);
    assert_eq!(
        report.removed_folders,
        vec![t.p(r"lib\Artist\Album"), t.p(r"lib\Artist")]
    );
    assert_eq!(
        files(&t.p("lib")),
        vec![
            r"Sorted\Artist\Album\01 Intro.flac",
            r"Sorted\Artist\Album\folder.jpg"
        ]
    );
    // Undo brings the folders back and removes the ones it made.
    let u = undo_all(&report.journal);
    assert!(u.problems.is_empty(), "{:?}", u.problems);
    assert_eq!(
        files(&t.p("lib")),
        vec![r"Artist\Album\01.flac", r"Artist\Album\folder.jpg"]
    );
    assert!(!t.p(r"lib\Sorted").exists());
}

#[test]
fn a_cancelled_run_is_undone() {
    let t = Temp::new("cancel");
    let tracks: Vec<TrackInfo> = (1..=6u8)
        .map(|n| {
            let p = t.file(&format!(r"in\{n}.flac"), &[n; 100]);
            track(&p, "Band", "Album", u32::from(n), &format!("Song {n}"))
        })
        .collect();
    let p = plan(&tracks, &opts(Mode::Move, &t.p("out"))).expect("plan");
    let cancel = AtomicBool::new(false);
    let mut finished = 0;
    let report = execute(
        &p,
        &t.journal(),
        &ExecOptions::default(),
        &cancel,
        &mut |e| {
            if let Event::Finished { .. } = e {
                finished += 1;
                if finished == 2 {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
        },
    )
    .expect("run");
    assert!(report.cancelled);
    assert_eq!(report.done(), 2);
    let not_run = report
        .outcomes
        .iter()
        .filter(|o| **o == Outcome::NotRun)
        .count();
    assert_eq!(not_run, 4);
    assert_eq!(
        read_journal(&report.journal).expect("journal").state,
        RunState::Cancelled
    );
    let u = undo_all(&report.journal);
    assert!(u.problems.is_empty(), "{:?}", u.problems);
    assert_eq!(u.restored, 2);
    assert!(u.steps.is_empty(), "the library was never updated");
    assert_eq!(u.moved.len(), 2);
    let expected: Vec<String> = (1..=6).map(|n| format!(r"in\{n}.flac")).collect();
    assert_eq!(files(&t.0), expected);
}

#[test]
fn cancelling_a_copy_deletes_the_partial_file() {
    let t = Temp::new("cancelcopy");
    let a = t.file(r"in\big.flac", &vec![1u8; 3 << 20]);
    let p = plan(
        &[track(&a, "A", "B", 1, "Big")],
        &opts(Mode::Copy, &t.p("out")),
    )
    .expect("plan");
    let cancel = AtomicBool::new(false);
    let report = execute(
        &p,
        &t.journal(),
        &ExecOptions::default(),
        &cancel,
        &mut |e| {
            if let Event::Bytes { .. } = e {
                cancel.store(true, Ordering::Relaxed);
            }
        },
    )
    .expect("run");
    assert!(report.cancelled);
    assert_eq!(report.outcomes[0], Outcome::Failed(Failure::Cancelled));
    assert!(files(&t.p("out")).is_empty(), "no partial copy is left");
    let u = undo_all(&report.journal);
    assert!(u.problems.is_empty(), "{:?}", u.problems);
    assert!(!t.p("out").exists());
    assert_eq!(fs::read(&a).expect("source").len(), 3 << 20);
}

#[test]
fn an_interrupted_run_is_settled_or_undone_from_its_journal() {
    for keep in [true, false] {
        let t = Temp::new(if keep { "crash-settle" } else { "crash-undo" });
        let tracks: Vec<TrackInfo> = (1..=5u8)
            .map(|n| {
                let p = t.file(&format!(r"in\{n}.flac"), &[n; 10]);
                track(&p, "Band", "Album", u32::from(n), &format!("Song {n}"))
            })
            .collect();
        let p = plan(&tracks, &opts(Mode::Move, &t.p("out"))).expect("plan");
        let mut finished = 0;
        let crashed = catch_unwind(AssertUnwindSafe(|| {
            execute(
                &p,
                &t.journal(),
                &ExecOptions::default(),
                &AtomicBool::new(false),
                &mut |e| {
                    if let Event::Finished { .. } = e {
                        finished += 1;
                        if finished == 3 {
                            panic!("simulated crash");
                        }
                    }
                },
            )
        }));
        assert!(crashed.is_err());
        let found = journals(&t.journal());
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].state, found[0].ops, found[0].done),
            (RunState::Interrupted, 5, 3)
        );
        if keep {
            let s = settle(&found[0].path).expect("settle");
            assert!(s.problems.is_empty(), "{:?}", s.problems);
            // The library still owes the three renames.
            assert_eq!(s.steps.len(), 3);
            assert_eq!(s.moved, s.steps);
            assert_eq!(files(&t.p("out")).len(), 3);
            assert_eq!(files(&t.p("in")).len(), 2);
        } else {
            let u = undo_all(&found[0].path);
            assert!(u.problems.is_empty(), "{:?}", u.problems);
            assert_eq!(u.restored, 3);
            assert_eq!(files(&t.p("in")).len(), 5);
            assert!(!t.p("out").exists());
        }
        assert!(journals(&t.journal()).is_empty());
    }
}

#[test]
fn undo_finds_moved_files_whose_records_were_lost() {
    let t = Temp::new("lost");
    let tracks: Vec<TrackInfo> = (1..=3u8)
        .map(|n| {
            let p = t.file(&format!(r"in\{n}.flac"), &[n; 50]);
            track(&p, "Band", "Album", u32::from(n), &format!("Song {n}"))
        })
        .collect();
    let p = plan(&tracks, &opts(Mode::Move, &t.p("out"))).expect("plan");
    let report = run(&p, &t.journal());
    assert_eq!(report.done(), 3);
    // Power lost before the last records reached the disk: no `done`, no `end`.
    let journal = fs::read_to_string(&report.journal).expect("journal");
    let cut: String = journal
        .lines()
        .filter(|l| !l.starts_with("done") && !l.starts_with("end"))
        .map(|l| format!("{l}\n"))
        .collect();
    fs::write(&report.journal, cut).expect("write");
    let info = read_journal(&report.journal).expect("journal");
    assert_eq!((info.state, info.done), (RunState::Interrupted, 0));
    let u = undo_all(&report.journal);
    assert!(u.problems.is_empty(), "{:?}", u.problems);
    assert_eq!(u.restored, 3);
    assert_eq!(
        files(&t.p("in")),
        vec!["1.flac".to_owned(), "2.flac".into(), "3.flac".into()]
    );
}

#[test]
fn a_file_left_under_a_temporary_name_comes_back() {
    for keep in [true, false] {
        let t = Temp::new(if keep { "parked-settle" } else { "parked-undo" });
        let from = t.file(r"lib\song.flac", b"abc");
        let to = t.p(r"lib\Song.flac");
        let tmp = t.p(r"lib\~lorem-deadbeef-1.tmp");
        // A case-only rename cut short between its two renames.
        let journal = format!(
            "lorem-organize\t1\nrun\tdeadbeef\nmode\trename\nstarted\t1\nop\t0\ta\t-\t3\t{}\t{}\nready\nbegin\t0\t3\npark\t0\t{}\n",
            text(&from),
            text(&to),
            text(&tmp)
        );
        let path = t.file(r"journal\organize-1-deadbeef.txt", journal.as_bytes());
        fs::rename(&from, &tmp).expect("park");
        assert_eq!(
            read_journal(&path).expect("journal").state,
            RunState::Interrupted
        );
        let report = if keep {
            settle(&path).expect("settle")
        } else {
            undo_all(&path)
        };
        assert!(report.problems.is_empty(), "{:?}", report.problems);
        assert_eq!(files(&t.p("lib")), vec!["song.flac"]);
        assert!(!path.exists());
    }
}

#[test]
fn library_rows_and_statistics_follow_a_swap_and_its_undo() {
    let t = Temp::new("db");
    let a = t.file(r"lib\X\a.flac", b"AAAA");
    let b = t.file(r"lib\X\b.flac", b"BB");
    // The titles swap the names.
    let ta = track(&a, "S", "W", 0, "b");
    let tb = track(&b, "S", "W", 0, "a");
    let mut db = Db::open_in_memory().expect("db");
    let ids = db
        .upsert_tracks(&[ta.clone(), tb.clone()], true)
        .expect("insert");
    db.record_play(&ta.key(), 1_700_000_000).expect("play");
    db.record_play(&ta.key(), 1_700_000_100).expect("play");
    db.set_rating(&tb.key(), 4).expect("rate");
    let swap = Options {
        mode: Mode::Rename,
        template: "%title%".into(),
        ..Options::default()
    };
    let p = plan(&[ta.clone(), tb.clone()], &swap).expect("plan");
    assert_eq!(p.ready(), 2);
    assert_eq!(p.ops.iter().filter(|o| o.park).count(), 1, "one parks");
    let report = run(&p, &t.journal());
    assert_eq!(report.done(), 2);
    assert_eq!(fs::read(&b).expect("b"), b"AAAA");
    assert_eq!(fs::read(&a).expect("a"), b"BB");
    assert_eq!(report.steps.len(), 3, "through a temporary name");
    assert_eq!(db.rename_files(&report.steps), Ok(3));
    library_updated(&report.journal).expect("library");
    let row = |db: &Db, t: &TrackInfo| db.track_by_path(&t.path, 0).expect("row").map(|r| r.0);
    assert_eq!(
        row(&db, &tb),
        Some(ids[0]),
        "a's row followed it to b's name"
    );
    assert_eq!(row(&db, &ta), Some(ids[1]));
    let stats = db.stats_for(&[ta.key(), tb.key()]).expect("stats");
    assert_eq!(stats[&tb.key()].play_count, 2);
    assert_eq!(stats[&ta.key()].rating, 4);
    // Open playlists follow too.
    let renames = Renames::new(&report.moved);
    assert_eq!(renames.get(&ta.path), Some(tb.path.as_str()));
    assert_eq!(renames.get(&tb.path.to_uppercase()), Some(ta.path.as_str()));

    let u = undo_all(&report.journal);
    assert!(u.problems.is_empty(), "{:?}", u.problems);
    assert_eq!(fs::read(&a).expect("a"), b"AAAA");
    assert_eq!(fs::read(&b).expect("b"), b"BB");
    assert_eq!(db.rename_files(&u.steps), Ok(3));
    assert_eq!(row(&db, &ta), Some(ids[0]));
    assert_eq!(row(&db, &tb), Some(ids[1]));
    let stats = db.stats_for(&[ta.key(), tb.key()]).expect("stats");
    assert_eq!(stats[&ta.key()].play_count, 2);
    assert_eq!(stats[&tb.key()].rating, 4);
}

#[test]
fn long_destinations_are_skipped_and_long_sources_still_move() {
    let t = Temp::new("long");
    let a = t.file(r"in\a.flac", b"a");
    let long = "y".repeat(150);
    let p = plan(
        &[track(&a, &long, &long, 1, &long)],
        &opts(Mode::Move, &t.p("out")),
    )
    .expect("plan");
    assert_eq!(p.ops[0].skip, Some(Skip::TooLong));
    // A source deeper than MAX_PATH moves out.
    let deep = format!(r"deep\{0}\{0}\{0}\song.flac", "d".repeat(100));
    let src = t.file(&deep, b"deep");
    assert!(src.as_os_str().len() > 300);
    let p = plan(
        &[track(&src, "Band", "Album", 1, "Deep")],
        &opts(Mode::Move, &t.p("out")),
    )
    .expect("plan");
    assert!(p.ops[0].ready());
    let report = run(&p, &t.journal());
    assert_eq!(report.done(), 1);
    assert_eq!(
        fs::read(t.p(r"out\Band\Album\01 Deep.flac")).expect("moved"),
        b"deep"
    );
}

#[test]
fn turkish_and_other_unicode_names_survive_the_trip() {
    let t = Temp::new("unicode");
    let a = t.file(r"in\şarkı.flac", b"a");
    let b = t.file(r"in\Ünlü\ışık.mp3", b"b");
    t.file(r"in\Ünlü\ışık.lrc", "[00:00.00]ışık".as_bytes());
    let tracks = vec![
        track(&a, "Barış Manço", "Dönence", 1, "Gülpembe"),
        track(&b, "İlhan İrem", "Pencere", 2, "Işığın Ölümü \u{1F3B5}"),
    ];
    let p = plan(&tracks, &opts(Mode::Move, &t.p("out"))).expect("plan");
    assert_eq!(p.ready(), 3);
    let report = run(&p, &t.journal());
    assert_eq!(report.done(), 3);
    assert_eq!(
        files(&t.p("out")),
        vec![
            "Barış Manço\\Dönence\\01 Gülpembe.flac",
            "İlhan İrem\\Pencere\\02 Işığın Ölümü \u{1F3B5}.lrc",
            "İlhan İrem\\Pencere\\02 Işığın Ölümü \u{1F3B5}.mp3",
        ]
    );
    let u = undo_all(&report.journal);
    assert!(u.problems.is_empty(), "{:?}", u.problems);
    assert_eq!(
        files(&t.p("in")),
        vec!["Ünlü\\ışık.lrc", "Ünlü\\ışık.mp3", "şarkı.flac"]
    );
}

/// The names in `dir` as the disk spells them.
fn names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(dir)
        .expect("folder")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    out
}

#[test]
fn case_only_renames_go_through_a_temporary_name() {
    let t = Temp::new("case");
    let a = t.file(r"lib\01 harbour lights.flac", b"a");
    let b = t.file(r"lib\şarkı.flac", b"b");
    let c = t.file(r"lib\ısık.flac", b"c");
    let tracks = vec![
        track(&a, "", "", 1, "Harbour Lights"),
        track(&b, "", "", 0, "Şarkı"),
        track(&c, "", "", 0, "ISIK"),
    ];
    let o = Options {
        mode: Mode::Rename,
        template: "[{tracknumber:pad(2)} ]%title%".into(),
        ..Options::default()
    };
    let p = plan(&tracks, &o).expect("plan");
    let op = |src: &Path| p.ops.iter().find(|o| o.from == src).expect("op");
    assert!(op(&a).has(Note::CaseOnly));
    // ş and Ş are one letter to NTFS ...
    assert!(op(&b).has(Note::CaseOnly));
    // ... the dotless ı and I are not: a plain rename.
    assert!(!op(&c).has(Note::CaseOnly) && op(&c).ready());
    let report = run(&p, &t.journal());
    assert_eq!(report.done(), 3);
    assert_eq!(
        names(&t.p("lib")),
        vec!["01 Harbour Lights.flac", "ISIK.flac", "Şarkı.flac"]
    );
    let u = undo_all(&report.journal);
    assert!(u.problems.is_empty(), "{:?}", u.problems);
    assert_eq!(
        names(&t.p("lib")),
        vec!["01 harbour lights.flac", "ısık.flac", "şarkı.flac"]
    );
}

#[test]
fn tracks_without_a_file_or_a_name_are_reported() {
    let t = Temp::new("unplaced");
    let a = t.file(r"in\a.flac", b"a");
    let b = t.file(r"in\b.flac", b"b");
    let tracks = vec![
        TrackInfo {
            path: "https://radio.example/stream".into(),
            ..TrackInfo::default()
        },
        track(&t.p(r"in\gone.flac"), "A", "B", 1, "C"),
        track(&a, "A", "B", 1, "C"),
        TrackInfo {
            path: r"relative\x.flac".into(),
            ..TrackInfo::default()
        },
        track(&b, "", "", 0, ""),
    ];
    let o = Options {
        template: "%album%".into(),
        ..opts(Mode::Move, &t.p("out"))
    };
    let p = plan(&tracks, &o).expect("plan");
    assert_eq!(
        p.unplaced,
        vec![
            (0, Unplaced::NotAFile),
            (1, Unplaced::Missing),
            (3, Unplaced::NotAFile),
            (4, Unplaced::EmptyName)
        ]
    );
    assert_eq!(p.ops.len(), 1);
    assert_eq!(
        plan(&tracks, &opts(Mode::Copy, Path::new("relative"))),
        Err(PlanError::NoRoot)
    );
}

#[test]
fn folder_files_stay_with_split_folders_and_blocked_paths_are_skipped() {
    let t = Temp::new("split");
    let a = t.file(r"in\Mix\1.flac", b"1");
    let b = t.file(r"in\Mix\2.flac", b"2");
    t.file(r"in\Mix\cover.jpg", b"jpg");
    let tracks = vec![track(&a, "A", "One", 1, "x"), track(&b, "B", "Two", 1, "y")];
    let p = plan(&tracks, &opts(Mode::Move, &t.p("out"))).expect("plan");
    assert_eq!(p.left, vec![(t.p(r"in\Mix\cover.jpg"), Left::FolderSplit)]);
    assert!(p.ops.iter().all(|o| o.role == Role::Audio && o.ready()));
    // A file where a folder should be.
    t.file(r"blocked\A", b"a file named like the artist folder");
    let p = plan(&tracks[..1], &opts(Mode::Move, &t.p("blocked"))).expect("plan");
    assert_eq!(p.ops[0].skip, Some(Skip::Blocked));
    // A folder where the file should be.
    fs::create_dir_all(t.p(r"dir\A\One\01 x.flac")).expect("folder");
    let p = plan(&tracks[..1], &opts(Mode::Move, &t.p("dir"))).expect("plan");
    assert_eq!(p.ops[0].skip, Some(Skip::Blocked));
}

#[test]
fn playlists_moving_with_their_folder_get_new_entries() {
    let t = Temp::new("m3u");
    let a = t.file(r"in\Album\01.flac", b"1");
    let b = t.file(r"in\Album\02.flac", b"2");
    let list = "#EXTM3U\r\n#EXTINF:1,One\r\n01.flac\r\n#EXTINF:1,Two\r\n02.flac\r\nhttp://radio.example/x\r\n";
    t.file(r"in\Album\album.m3u8", list.as_bytes());
    let tracks = vec![
        track(&a, "A", "Alb", 1, "One"),
        track(&b, "A", "Alb", 2, "Two"),
    ];
    let p = plan(&tracks, &opts(Mode::Move, &t.p("out"))).expect("plan");
    let playlist = p
        .ops
        .iter()
        .find(|o| o.role == Role::Folder)
        .expect("playlist op");
    assert_eq!(playlist.rewrite, Some(Rewrite::Playlist));
    let report = run(&p, &t.journal());
    assert_eq!(report.done(), 3);
    assert_eq!(
        fs::read_to_string(t.p(r"out\A\Alb\album.m3u8")).expect("playlist"),
        "#EXTM3U\r\n#EXTINF:1,One\r\n01 One.flac\r\n#EXTINF:1,Two\r\n02 Two.flac\r\nhttp://radio.example/x\r\n"
    );
    let u = undo_all(&report.journal);
    assert!(u.problems.is_empty(), "{:?}", u.problems);
    assert_eq!(
        fs::read_to_string(t.p(r"in\Album\album.m3u8")).expect("playlist"),
        list
    );
}

#[test]
fn rotated_names_and_their_lyrics_complete() {
    let t = Temp::new("rotate");
    let mut tracks = Vec::new();
    for (name, title) in [("a", "b"), ("b", "c"), ("c", "a")] {
        let p = t.file(&format!(r"lib\{name}.flac"), name.as_bytes());
        t.file(
            &format!(r"lib\{name}.lrc"),
            format!("[00:00.00]{name}").as_bytes(),
        );
        tracks.push(track(&p, "", "", 0, title));
    }
    let o = Options {
        mode: Mode::Rename,
        template: "%title%".into(),
        ..Options::default()
    };
    let p = plan(&tracks, &o).expect("plan");
    assert_eq!(p.ready(), 6);
    // One audio file and one lyrics file park to break the two cycles.
    assert_eq!(p.ops.iter().filter(|o| o.park).count(), 2);
    let report = run(&p, &t.journal());
    assert_eq!(report.done(), 6);
    for (name, was) in [("a", "c"), ("b", "a"), ("c", "b")] {
        let audio = fs::read_to_string(t.p(&format!(r"lib\{name}.flac"))).expect("audio");
        let lyrics = fs::read_to_string(t.p(&format!(r"lib\{name}.lrc"))).expect("lyrics");
        assert_eq!((audio.as_str(), lyrics), (was, format!("[00:00.00]{was}")));
    }
    assert_eq!(
        report.steps.len(),
        4,
        "three renames and one temporary name"
    );
    // Planned again for the files where they are now: nothing runs, no journal.
    let now: Vec<TrackInfo> = ["a", "b", "c"]
        .iter()
        .map(|name| track(&t.p(&format!(r"lib\{name}.flac")), "", "", 0, name))
        .collect();
    let again = plan(&now, &o).expect("plan");
    assert_eq!(again.ready(), 0);
    assert!(again
        .ops
        .iter()
        .all(|o| o.skip == Some(Skip::InPlace) || o.role == Role::Side));
    let second = run(&again, &t.journal());
    assert_eq!(second.journal, PathBuf::new());
    assert_eq!(journals(&t.journal()).len(), 1);
    let u = undo_all(&report.journal);
    assert!(u.problems.is_empty(), "{:?}", u.problems);
    for name in ["a", "b", "c"] {
        let audio = fs::read_to_string(t.p(&format!(r"lib\{name}.flac"))).expect("audio");
        assert_eq!(audio, name);
    }
    assert_eq!(names(&t.p("lib")).len(), 6, "no temporary file is left");
    assert!(journals(&t.journal()).is_empty());
}

#[test]
fn files_going_with_a_failed_audio_file_stay() {
    let t = Temp::new("owner");
    let a = t.file(r"in\a.flac", b"a");
    let lyrics = t.file(r"in\a.lrc", b"lrc");
    let p = plan(
        &[track(&a, "A", "B", 1, "C")],
        &opts(Mode::Move, &t.p("out")),
    )
    .expect("plan");
    assert_eq!(p.ready(), 2);
    // The destination appears after planning.
    t.file(r"out\A\B\01 C.flac", b"intruder");
    let report = run(&p, &t.journal());
    assert_eq!(
        report.outcomes,
        vec![
            Outcome::Failed(Failure::Occupied),
            Outcome::Failed(Failure::OwnerFailed)
        ]
    );
    assert_eq!(fs::read(&a).expect("audio"), b"a");
    assert_eq!(fs::read(&lyrics).expect("lyrics"), b"lrc");
    assert_eq!(files(&t.p("out")), vec![r"A\B\01 C.flac"]);
    let u = undo_all(&report.journal);
    assert!(u.problems.is_empty(), "{:?}", u.problems);
    assert_eq!(u.restored, 0);
    assert_eq!(files(&t.p("out")), vec![r"A\B\01 C.flac"], "not ours: kept");
}

/// Timing for the report: `cargo test --release --test organize -- --ignored
/// --nocapture`.
#[test]
#[ignore = "timing; run with --ignored --nocapture"]
fn organizing_thousands_of_files() {
    let t = Temp::new("perf");
    let mut tracks = Vec::new();
    for album in 0..250 {
        t.file(&format!(r"in\{album:03}\cover.jpg"), b"jpg");
        for n in 1..=20u32 {
            let p = t.file(&format!(r"in\{album:03}\{n:02}.flac"), &[0u8; 2048]);
            let artist = format!("Artist {}", album % 50);
            tracks.push(track(
                &p,
                &artist,
                &format!("Album {album}"),
                n,
                &format!("Song {n}"),
            ));
        }
    }
    let clock = Instant::now();
    let p = plan(&tracks, &opts(Mode::Move, &t.p("out"))).expect("plan");
    let planned = clock.elapsed();
    assert_eq!(p.ready(), 5250);
    let clock = Instant::now();
    let report = run(&p, &t.journal());
    let executed = clock.elapsed();
    assert_eq!(report.done(), 5250);
    let mut db = Db::open_in_memory().expect("db");
    db.upsert_tracks(&tracks, true).expect("insert");
    let clock = Instant::now();
    db.rename_files(&report.steps).expect("rename");
    let renamed = clock.elapsed();
    let clock = Instant::now();
    let u = undo_all(&report.journal);
    let undone = clock.elapsed();
    assert!(u.problems.is_empty());
    println!(
        "5,000 files + 250 covers: plan {planned:?}, execute {executed:?}, db {renamed:?}, undo {undone:?}"
    );
}

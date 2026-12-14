//! Phase 8: tag editing through the controller on the demo fixture — the
//! selection the tag tools work on, Auto track number, writes held back while
//! their file plays (`Tag update queued (file in use)`, §11), and the writer's
//! results reaching the playlists and the library.

use lorem::app::commands::Cmd;
use lorem::app::controller::{Controller, QUEUED};
use lorem::app::model::{Model, PlayStatus};
use lorem::library::track::TrackInfo;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::tags::write::Edit;
use lorem::ui::state::UiState;
use lorem::ui::theme::{SystemTheme, ThemeMode};

fn gfx() -> (ComGuard, Gfx) {
    let com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    (com, gfx)
}

fn controller(gfx: &Gfx) -> Controller {
    let m = Model::demo(PlayStatus::Playing);
    let u = UiState::new(ThemeMode::Light, SystemTheme::default());
    let mut c = Controller::new(m, u);
    c.layout(gfx, 1280, 769);
    c.take_effects();
    c
}

fn path_of(c: &Controller, row: usize) -> String {
    let p = &c.m.playlists[c.m.active];
    c.m.store.get(p.items[row]).expect("track").path.clone()
}

fn select(c: &mut Controller, rows: &[usize]) {
    let p = &mut c.m.playlists[c.m.active];
    p.clear_selection();
    for &r in rows {
        p.set_selected(r, true);
    }
}

fn set(name: &str, v: &str) -> Edit {
    Edit::Set {
        name: name.into(),
        values: vec![v.into()],
    }
}

#[test]
fn selection_is_in_playlist_order_without_duplicates() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    select(&mut c, &[7, 2, 5]);
    let got: Vec<String> = c.tag_selection().iter().map(|t| t.path.clone()).collect();
    assert_eq!(got, vec![path_of(&c, 2), path_of(&c, 5), path_of(&c, 7)]);
    // The same file twice in a playlist is edited once.
    let id = c.m.playlists[c.m.active].items[2];
    c.m.playlists[c.m.active].items.push(id);
    let n = c.m.playlists[c.m.active].len();
    select(&mut c, &[2, n - 1]);
    assert_eq!(c.tag_selection().len(), 1);
}

#[test]
fn auto_track_number_numbers_the_selection() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    // Stopped: no file is in use.
    c.exec(&gfx, Cmd::Stop);
    c.take_effects();
    select(&mut c, &[12, 13, 14]);
    c.exec(&gfx, Cmd::AutoTrackNumber);
    let fx = c.take_effects();
    assert_eq!(fx.tag_writes.len(), 1);
    let batch = &fx.tag_writes[0];
    assert_eq!(batch.len(), 3);
    for (i, (path, edits)) in batch.iter().enumerate() {
        assert_eq!(path, &path_of(&c, 12 + i));
        assert_eq!(
            edits,
            &vec![
                set("Track number", &(i + 1).to_string()),
                set("Total tracks", "3")
            ]
        );
    }
}

#[test]
fn writes_to_the_playing_file_wait_for_the_track_change() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    let playing = c.m.now.as_ref().expect("now playing").info.path.clone();
    let other = path_of(&c, 2);
    assert_ne!(playing, other);
    c.write_tags(vec![
        (playing.clone(), vec![set("Title", "New")]),
        (other.clone(), vec![set("Title", "Other")]),
    ]);
    let fx = c.take_effects();
    assert_eq!(
        fx.tag_writes,
        vec![vec![(other.clone(), vec![set("Title", "Other")])]]
    );
    assert_eq!(c.u.message.as_ref().map(|m| m.0.as_str()), Some(QUEUED));
    // A second edit of the same file joins the queued one.
    c.write_tags(vec![(playing.clone(), vec![set("Genre", "Ambient")])]);
    assert!(c.take_effects().tag_writes.is_empty());
    // Pausing keeps the file open.
    c.exec(&gfx, Cmd::Pause);
    assert!(c.take_effects().tag_writes.is_empty());
    // Stopping releases it: the queued edits go to the writer, in order.
    c.exec(&gfx, Cmd::Stop);
    let fx = c.take_effects();
    assert_eq!(
        fx.tag_writes,
        vec![vec![(
            playing.clone(),
            vec![set("Title", "New"), set("Genre", "Ambient")]
        )]]
    );
    assert!(c.take_deferred_tags().is_empty());
}

#[test]
fn deferred_writes_are_handed_over_at_exit() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    let playing = c.m.now.as_ref().expect("now playing").info.path.clone();
    c.write_tags(vec![(playing.clone(), vec![set("Title", "New")])]);
    assert_eq!(
        c.take_deferred_tags(),
        vec![(playing, vec![set("Title", "New")])]
    );
}

#[test]
fn written_tags_reach_the_playlist_and_the_library() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    let id = c.m.playlists[c.m.active].items[2];
    let old = c.m.store.get(id).expect("track").as_ref().clone();
    // The library's play statistics survive the re-read file.
    let mut stats = old.clone();
    stats.rating = 4;
    stats.play_count = 7;
    c.m.store.upsert(stats);
    let fresh = TrackInfo {
        title: "Paper Boats (Remastered)".into(),
        rating: 0,
        play_count: 0,
        ..old.clone()
    };
    c.tags_written(
        vec![
            (old.path.clone(), Ok(fresh)),
            ("C:\\Music\\gone.flac".into(), Err("File not found".into())),
        ],
        Vec::new(),
    );
    let t = c.m.store.get(id).expect("track");
    assert_eq!(t.title, "Paper Boats (Remastered)");
    assert_eq!((t.rating, t.play_count), (4, 7));
    let fx = c.take_effects();
    let tagged: Vec<&str> = fx.tagged.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(tagged, vec!["Paper Boats (Remastered)"]);
    assert_eq!(
        c.u.message.as_ref().map(|m| m.0.as_str()),
        Some("Cannot write tags: gone.flac (File not found)")
    );
}

/// Faz 46: the scan's true peak and loudness range are measurements, not tags: they
/// reach the store at once and survive the file being read again.
#[test]
fn measured_loudness_survives_written_tags() {
    use lorem::library::db::Loudness;
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    let id = c.m.playlists[c.m.active].items[2];
    let old = c.m.store.get(id).expect("track").as_ref().clone();
    let l = Loudness {
        true_peak: Some(0.42),
        lra: Some(6.4),
        album_true_peak: Some(0.61),
        album_lra: Some(7.9),
    };
    c.apply_loudness(&[(old.path.clone(), old.subsong, l)]);
    let t = c.m.store.get(id).expect("track");
    assert_eq!(Loudness::of(t), l);
    assert_eq!(t.field("true_peak").as_deref(), Some("+0.42 dBTP"));
    assert_eq!(t.field("lra").as_deref(), Some("6.4 LU"));
    // Files the store does not hold are left out.
    c.apply_loudness(&[("C:\\Music\\gone.flac".into(), 0, l)]);
    let fresh = TrackInfo {
        rg_track_gain: Some(-6.53),
        ..old.clone()
    };
    c.tags_written(vec![(old.path.clone(), Ok(fresh))], Vec::new());
    let t = c.m.store.get(id).expect("track");
    assert_eq!(t.rg_track_gain, Some(-6.53));
    assert_eq!(Loudness::of(t), l);
}

#[test]
fn properties_and_format_dialogs_are_window_commands() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    select(&mut c, &[2]);
    c.exec(&gfx, Cmd::Properties);
    c.exec(&gfx, Cmd::FormatFromFileName);
    let fx = c.take_effects();
    assert_eq!(fx.platform, vec![Cmd::Properties, Cmd::FormatFromFileName]);
    assert!(fx.tag_writes.is_empty());
}

#[test]
fn cover_commands_are_window_commands() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    select(&mut c, &[2]);
    for cmd in [Cmd::SaveCover, Cmd::CopyCover, Cmd::EmbedCover] {
        c.exec(&gfx, cmd);
    }
    let fx = c.take_effects();
    assert_eq!(
        fx.platform,
        vec![Cmd::SaveCover, Cmd::CopyCover, Cmd::EmbedCover]
    );
    assert!(
        fx.tag_writes.is_empty(),
        "the window embeds through the writer"
    );
    // §12: the art menu offers what the shown cover and the selection allow.
    let enabled = |has_art, sel| -> Vec<bool> {
        lorem::app::menus::art_context(has_art, sel)
            .items
            .iter()
            .map(|i| i.enabled)
            .collect()
    };
    assert_eq!(enabled(true, true), vec![true, true, true]);
    assert_eq!(enabled(true, false), vec![true, true, false]);
    assert_eq!(enabled(false, true), vec![false, false, false]);
}

/// Waits (at most 5 s) for the first event `pick` accepts.
fn wait_for<T>(
    t: &lorem::app::tagger::Tagger,
    mut pick: impl FnMut(lorem::app::tagger::TagEvent) -> Option<T>,
) -> T {
    let start = std::time::Instant::now();
    loop {
        for e in t.take() {
            if let Some(v) = pick(e) {
                return v;
            }
        }
        assert!(
            start.elapsed().as_secs() < 5,
            "no answer from the tag writer"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn tag_writer_writes_and_rereads_real_files() {
    use lorem::app::tagger::{TagEvent, Tagger};
    use lorem::audio::fixtures::{write_wav_tagged, InfoTags, Pcm};

    let dir = std::env::temp_dir().join(format!("lorem-tagger-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("01 Paper Boats.wav");
    let tags = InfoTags {
        title: "Paper Boats".into(),
        artist: "Northern Static".into(),
        album: "Low Tide Radio".into(),
        genre: "Indie Rock".into(),
        date: "2019".into(),
        track: 3,
    };
    write_wav_tagged(&path, 44100, 2, Pcm::I16, &vec![0.0; 4410 * 2], &tags).expect("wav");
    let p = path.to_string_lossy().into_owned();
    let missing = dir.join("missing.wav").to_string_lossy().into_owned();

    let t = Tagger::start(None);
    t.write(vec![
        (
            p.clone(),
            vec![
                Edit::Set {
                    name: "Title".into(),
                    values: vec!["Paper Boats (Live)".into()],
                },
                Edit::Set {
                    name: "Genre".into(),
                    values: vec!["Dream Pop".into(), "Indie Rock".into()],
                },
            ],
        ),
        (
            missing.clone(),
            vec![Edit::Set {
                name: "Title".into(),
                values: vec!["X".into()],
            }],
        ),
    ]);
    let results = wait_for(&t, |e| match e {
        TagEvent::Written { results, .. } => Some(results),
        _ => None,
    });
    assert_eq!(results.len(), 2);
    let (rp, r) = &results[0];
    assert_eq!(rp, &p);
    let info = r.as_ref().expect("written");
    assert_eq!(info.title, "Paper Boats (Live)");
    assert_eq!(info.genre, "Dream Pop; Indie Rock");
    assert_eq!(info.artist, "Northern Static", "untouched fields are kept");
    assert_eq!(info.album, "Low Tide Radio");
    assert!(results[1].1.is_err(), "a missing file is an error");

    // Reading gives the editable fields with both genre values.
    t.read(7, vec![p.clone()]);
    let files = wait_for(&t, |e| match e {
        TagEvent::Fields { seq: 7, files } => Some(files),
        _ => None,
    });
    let fields = files[0].1.as_ref().expect("fields");
    assert!(fields.writable);
    let get = |n: &str| {
        fields
            .fields
            .iter()
            .find(|f| f.name == n)
            .map(|f| f.values.clone())
            .unwrap_or_default()
    };
    assert_eq!(get("Title"), vec!["Paper Boats (Live)".to_string()]);
    assert_eq!(
        get("Genre"),
        vec!["Dream Pop".to_string(), "Indie Rock".to_string()]
    );
    assert_eq!(get("Track number"), vec!["3".to_string()]);

    // Removing a field.
    t.write(vec![(
        p.clone(),
        vec![Edit::Remove {
            name: "Genre".into(),
        }],
    )]);
    let results = wait_for(&t, |e| match e {
        TagEvent::Written { results, .. } => Some(results),
        _ => None,
    });
    assert_eq!(results[0].1.as_ref().expect("written").genre, "");
    drop(t);
    let _ = std::fs::remove_dir_all(&dir);
}

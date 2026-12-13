//! Phase 5 playlist editing through the controller (demo fixture, layout A,
//! 1280×769, scale 1.0): tabs, columns, moving rows and the item edits.

use lorem::app::commands::Cmd;
use lorem::app::controller::{Controller, InlineEdit, MIN_COL_W};
use lorem::app::model::{Model, PlayStatus};
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::sys::window::{Mods, MouseButton};
use lorem::ui::state::UiState;
use lorem::ui::theme::{SystemTheme, ThemeMode};
use lorem::ui::widgets::listview::{self, Col};

const NONE: Mods = Mods::NONE;
const SHIFT: Mods = Mods {
    ctrl: false,
    shift: true,
    alt: false,
};

fn setup() -> (ComGuard, Gfx) {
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

fn names(c: &Controller) -> Vec<String> {
    c.m.playlists.iter().map(|p| p.name.clone()).collect()
}

fn center(r: lorem::geom::Rect) -> (i32, i32) {
    (r.x + r.w / 2, r.y + r.h / 2)
}

fn press_drag_release(c: &mut Controller, gfx: &Gfx, from: (i32, i32), to: &[(i32, i32)]) {
    c.mouse_move(gfx, from.0, from.1, NONE);
    c.mouse_down(gfx, MouseButton::Left, from.0, from.1, NONE, false);
    let mut last = from;
    for &(x, y) in to {
        c.mouse_move(gfx, x, y, NONE);
        last = (x, y);
    }
    c.mouse_up(gfx, MouseButton::Left, last.0, last.1, NONE);
}

/// Client y of the middle of item `i` of the active playlist.
fn item_y(c: &Controller, i: usize) -> i32 {
    let cache = &c.u.lists[c.m.active];
    let scroll = c.m.active_playlist().map(|p| p.scroll_y).unwrap_or(0);
    let y = cache.groups.item_y(i).expect("item") as i64 - scroll;
    c.f.rows.y + y as i32 + cache.groups.row_h as i32 / 2
}

fn playing_item(c: &Controller) -> (Option<usize>, Option<usize>) {
    c.m.now
        .as_ref()
        .map(|n| (n.playlist, n.item))
        .unwrap_or((None, None))
}

#[test]
fn tabs_close_reorder_duplicate_and_rename() {
    let (_com, gfx) = setup();
    let mut c = controller(&gfx);
    assert_eq!(names(&c), ["Default", "Late Night", "Jazz", "New Playlist"]);
    assert_eq!(playing_item(&c).0, Some(0));

    // Middle click closes a tab; the playing playlist index is unaffected.
    let (x, y) = center(c.f.tabs[1]);
    c.mouse_down(&gfx, MouseButton::Middle, x, y, NONE, false);
    c.mouse_up(&gfx, MouseButton::Middle, x, y, NONE);
    assert_eq!(names(&c), ["Default", "Jazz", "New Playlist"]);
    assert_eq!(c.m.active, 0);

    // Dragging the first tab past the middle of the second swaps them; the
    // playing item follows its playlist.
    let from = center(c.f.tabs[0]);
    let second = c.f.tabs[1];
    let past = (second.x + second.w * 3 / 4, from.1);
    press_drag_release(&mut c, &gfx, from, &[(from.0 + 10, from.1), past]);
    assert_eq!(names(&c), ["Jazz", "Default", "New Playlist"]);
    assert_eq!(c.m.active, 1, "the dragged tab stays active");
    assert_eq!(playing_item(&c).0, Some(1));

    // Duplicate: a copy right after the source, activated.
    let items = c.m.playlists[1].items.clone();
    c.exec(&gfx, Cmd::DuplicatePlaylist);
    assert_eq!(
        names(&c),
        ["Jazz", "Default", "Default (2)", "New Playlist"]
    );
    assert_eq!(c.m.active, 2);
    assert_eq!(c.m.playlists[2].items, items);
    assert_eq!(playing_item(&c).0, Some(1));

    // Double click starts the rename box with the current name; Enter commits.
    c.take_effects();
    let (x, y) = center(c.f.tabs[2]);
    c.mouse_down(&gfx, MouseButton::Left, x, y, NONE, true);
    c.mouse_up(&gfx, MouseButton::Left, x, y, NONE);
    let fx = c.take_effects();
    match fx.inline_edit {
        Some(InlineEdit::Show { text, rect }) => {
            assert_eq!(text, "Default (2)");
            assert!(c.f.tab_strip.contains(rect.x, rect.y));
        }
        other => panic!("no rename box: {other:?}"),
    }
    assert!(c.is_renaming());
    c.end_rename(&gfx, Some("  Road Trip ".into()));
    assert_eq!(c.m.playlists[2].name, "Road Trip");
    assert_eq!(c.take_effects().inline_edit, Some(InlineEdit::Hide));
    // F2 + Esc (cancel) keeps the name; an empty name is ignored.
    c.exec(&gfx, Cmd::RenamePlaylist);
    c.end_rename(&gfx, None);
    c.exec(&gfx, Cmd::RenamePlaylist);
    c.end_rename(&gfx, Some("   ".into()));
    assert_eq!(c.m.playlists[2].name, "Road Trip");

    // Ctrl+W closes the active tab; closing the playing playlist detaches the
    // playing track (it keeps playing).
    c.exec(&gfx, Cmd::ClosePlaylist);
    assert_eq!(names(&c), ["Jazz", "Default", "New Playlist"]);
    assert_eq!(c.m.active, 2);
    let (x, y) = center(c.f.tabs[1]);
    c.mouse_down(&gfx, MouseButton::Middle, x, y, NONE, false);
    assert_eq!(names(&c), ["Jazz", "New Playlist"]);
    assert_eq!(playing_item(&c), (None, None));
    assert_eq!(c.m.status, PlayStatus::Playing);

    // The last tab is replaced by an empty "Default".
    c.exec(&gfx, Cmd::ClosePlaylist);
    c.exec(&gfx, Cmd::ClosePlaylist);
    assert_eq!(names(&c), ["Default"]);
    assert!(c.m.playlists[0].is_empty());
    assert_eq!(c.m.active, 0);
}

#[test]
fn columns_toggle_resize_move_and_reset() {
    let (_com, gfx) = setup();
    let mut c = controller(&gfx);
    let cols = |c: &Controller| c.u.cols_a.iter().map(|s| s.col).collect::<Vec<_>>();
    assert_eq!(
        cols(&c),
        [
            Col::Mark,
            Col::Number,
            Col::Title,
            Col::Artist,
            Col::Album,
            Col::Duration
        ]
    );

    // Header context menu entries toggle optional columns (appended at the end).
    let date = Col::OPTIONAL
        .iter()
        .position(|&k| k == Col::Date)
        .expect("date") as u8;
    c.exec(&gfx, Cmd::ToggleColumn(date));
    assert_eq!(cols(&c).last(), Some(&Col::Date));
    c.exec(&gfx, Cmd::ToggleColumn(date));
    assert!(!cols(&c).contains(&Col::Date));

    // Dragging the Artist divider resizes it (min 24).
    let layout = listview::layout_columns(c.f.header, &c.u.cols_a, 1.0);
    let artist = layout
        .iter()
        .position(|(k, _)| *k == Col::Artist)
        .expect("artist");
    let edge = layout[artist].1.right() - 1;
    let y = c.f.header.y + c.f.header.h / 2;
    press_drag_release(&mut c, &gfx, (edge, y), &[(edge + 30, y)]);
    assert_eq!(c.u.cols_a[artist].width, 230);
    // Title absorbs the change, so the Artist divider stays where it was.
    let layout = listview::layout_columns(c.f.header, &c.u.cols_a, 1.0);
    assert_eq!(layout[artist].1.right() - 1, edge);
    press_drag_release(&mut c, &gfx, (edge, y), &[(edge - 1000, y)]);
    assert_eq!(c.u.cols_a[artist].width, MIN_COL_W);

    // The Title divider trades width with its right neighbour.
    c.exec(&gfx, Cmd::ResetColumns);
    let layout = listview::layout_columns(c.f.header, &c.u.cols_a, 1.0);
    let title = layout
        .iter()
        .position(|(k, _)| *k == Col::Title)
        .expect("title");
    let edge = layout[title].1.right() - 1;
    press_drag_release(&mut c, &gfx, (edge, y), &[(edge - 50, y)]);
    assert_eq!(c.u.cols_a[title + 1].width, 250);

    // Dragging the Album header before Artist moves it; the insertion mark
    // shows during the drag.
    c.exec(&gfx, Cmd::ResetColumns);
    let layout = listview::layout_columns(c.f.header, &c.u.cols_a, 1.0);
    let album = center(layout[4].1);
    let artist_r = layout[3].1;
    c.mouse_move(&gfx, album.0, album.1, NONE);
    c.mouse_down(&gfx, MouseButton::Left, album.0, album.1, NONE, false);
    c.mouse_move(&gfx, artist_r.x + 10, album.1, NONE);
    assert_eq!(c.u.header_insert, Some(3));
    c.mouse_up(&gfx, MouseButton::Left, artist_r.x + 10, album.1, NONE);
    assert_eq!(c.u.header_insert, None);
    assert_eq!(&cols(&c)[2..5], [Col::Title, Col::Album, Col::Artist]);

    c.exec(&gfx, Cmd::ResetColumns);
    assert_eq!(c.u.cols_a, listview::columns_a());
}

#[test]
fn rows_move_by_drag_and_edit_commands() {
    let (_com, gfx) = setup();
    let mut c = controller(&gfx);
    let before = c.m.playlists[0].items.clone();
    let (pl, playing) = playing_item(&c);
    assert_eq!(pl, Some(0));
    let playing = playing.expect("playing item");
    let playing_id = before[playing];
    // Two neighbouring rows before the playing one (the fixture plays row ≥ 2)
    // or right after it.
    let a = if playing >= 2 { 0 } else { playing + 1 };

    // Select rows a..=a+1 and drag them into the gap after row a+4.
    let x = c.f.rows.x + 300;
    c.mouse_move(&gfx, x, item_y(&c, a), NONE);
    c.mouse_down(&gfx, MouseButton::Left, x, item_y(&c, a), NONE, false);
    c.mouse_up(&gfx, MouseButton::Left, x, item_y(&c, a), NONE);
    c.mouse_move(&gfx, x, item_y(&c, a + 1), SHIFT);
    c.mouse_down(&gfx, MouseButton::Left, x, item_y(&c, a + 1), SHIFT, false);
    c.mouse_up(&gfx, MouseButton::Left, x, item_y(&c, a + 1), SHIFT);
    assert_eq!(c.m.playlists[0].selected(), vec![a, a + 1]);
    let target = item_y(&c, a + 4) + 6; // lower half of row a+4 → gap a+5
    c.mouse_move(&gfx, x, item_y(&c, a), NONE);
    c.mouse_down(&gfx, MouseButton::Left, x, item_y(&c, a), NONE, false);
    c.mouse_move(&gfx, x, item_y(&c, a) + 8, NONE);
    c.mouse_move(&gfx, x, target, NONE);
    assert_eq!(c.u.insert_mark, Some(a + 5));
    c.mouse_up(&gfx, MouseButton::Left, x, target, NONE);
    assert_eq!(c.u.insert_mark, None);
    let after = c.m.playlists[0].items.clone();
    let mut expected = before.clone();
    let moved: Vec<u32> = expected.drain(a..a + 2).collect();
    expected.splice(a + 3..a + 3, moved);
    assert_eq!(after, expected);
    assert_eq!(c.m.playlists[0].selected(), vec![a + 3, a + 4]);
    // The playing item follows its track.
    let now = playing_item(&c).1.expect("still in the playlist");
    assert_eq!(after[now], playing_id);

    // Del removes the selection; the focused row becomes the selection.
    c.exec(&gfx, Cmd::Remove);
    assert_eq!(c.m.playlists[0].len(), before.len() - 2);
    assert_eq!(c.m.playlists[0].selected_count(), 1);
    let now = playing_item(&c).1.expect("still in the playlist");
    assert_eq!(c.m.playlists[0].items[now], playing_id);

    // Crop keeps only the selection.
    let keep = c.m.playlists[0].selected();
    let kept: Vec<u32> = keep.iter().map(|&i| c.m.playlists[0].items[i]).collect();
    c.exec(&gfx, Cmd::Crop);
    assert_eq!(c.m.playlists[0].items, kept);

    // Removing the playing item detaches it; playback goes on.
    c.exec(&gfx, Cmd::SelectAll);
    c.exec(&gfx, Cmd::Remove);
    assert!(c.m.playlists[0].is_empty());
    assert_eq!(playing_item(&c), (Some(0), None));
    assert_eq!(c.m.status, PlayStatus::Playing);
}

fn ids(c: &Controller, pl: usize) -> Vec<u32> {
    c.m.playlists[pl].items.clone()
}

fn artists(c: &Controller, pl: usize) -> Vec<String> {
    c.m.playlists[pl]
        .items
        .iter()
        .map(|id| {
            c.m.store
                .get(*id)
                .map(|t| t.artist.clone())
                .unwrap_or_default()
        })
        .collect()
}

#[test]
fn undo_redo_moves_removes_and_sorts() {
    let (_com, gfx) = setup();
    let mut c = controller(&gfx);
    let original = ids(&c, 0);
    let playing_id = c.m.now.as_ref().map(|n| n.track).expect("playing");

    // Remove two rows, then undo / redo.
    c.m.playlists[0].clear_selection();
    c.m.playlists[0].set_selected(5, true);
    c.m.playlists[0].set_selected(7, true);
    c.exec(&gfx, Cmd::Remove);
    let removed = ids(&c, 0);
    assert_eq!(removed.len(), original.len() - 2);
    c.exec(&gfx, Cmd::Undo);
    assert_eq!(ids(&c, 0), original);
    assert_eq!(
        c.m.playlists[0].selected(),
        vec![5, 7],
        "restored rows are selected"
    );
    c.exec(&gfx, Cmd::Redo);
    assert_eq!(ids(&c, 0), removed);
    c.exec(&gfx, Cmd::Undo);

    // Header click sorts by the column (ascending, then descending) and shows
    // the indicator; the playing item follows its track.
    let layout = listview::layout_columns(c.f.header, &c.u.cols_a, 1.0);
    let artist = center(layout[3].1);
    c.mouse_move(&gfx, artist.0, artist.1, NONE);
    c.mouse_down(&gfx, MouseButton::Left, artist.0, artist.1, NONE, false);
    c.mouse_up(&gfx, MouseButton::Left, artist.0, artist.1, NONE);
    let a = artists(&c, 0);
    let mut sorted = a.clone();
    sorted.sort_by_key(|s| s.to_lowercase());
    assert_eq!(a, sorted);
    assert_eq!(c.m.playlists[0].sort, Some(("artist".to_string(), false)));
    let now = c.m.now.as_ref().and_then(|n| n.item).expect("item");
    assert_eq!(ids(&c, 0)[now], playing_id);
    c.mouse_down(&gfx, MouseButton::Left, artist.0, artist.1, NONE, false);
    c.mouse_up(&gfx, MouseButton::Left, artist.0, artist.1, NONE);
    let d = artists(&c, 0);
    let mut rsorted = sorted.clone();
    rsorted.reverse();
    assert_eq!(d, rsorted);
    assert_eq!(c.m.playlists[0].sort, Some(("artist".to_string(), true)));

    // Both sorts undo back to the original order; the indicator goes away.
    c.exec(&gfx, Cmd::Undo);
    c.exec(&gfx, Cmd::Undo);
    assert_eq!(ids(&c, 0), original);
    assert_eq!(c.m.playlists[0].sort, None);
    let now = c.m.now.as_ref().and_then(|n| n.item).expect("item");
    assert_eq!(ids(&c, 0)[now], playing_id);

    // Edit › Sort › Reverse and Randomize keep the same tracks.
    c.exec(&gfx, Cmd::SortReverse);
    let mut rev = original.clone();
    rev.reverse();
    assert_eq!(ids(&c, 0), rev);
    c.exec(&gfx, Cmd::SortRandomize);
    let mut shuffled = ids(&c, 0);
    shuffled.sort_unstable();
    let mut all = original.clone();
    all.sort_unstable();
    assert_eq!(shuffled, all);
    c.exec(&gfx, Cmd::SortTitle);
    assert_eq!(c.m.playlists[0].sort, Some(("title".to_string(), false)));
}

#[test]
fn duplicates_copy_paste_and_drop_targets() {
    let (_com, gfx) = setup();
    let mut c = controller(&gfx);
    let original = ids(&c, 0);

    // Copy rows 0–1 and paste them below the focused row 3 (same process: the
    // internal references are used directly).
    c.m.playlists[0].clear_selection();
    c.m.playlists[0].select_range(0, 1, true);
    c.exec(&gfx, Cmd::Copy);
    let clip = c.take_effects().clipboard.expect("clipboard data");
    assert_eq!(clip.files.len(), 2);
    assert_eq!(clip.text.lines().count(), 2);
    c.m.playlists[0].click(3);
    c.paste(
        &gfx,
        lorem::app::controller::PasteData {
            files: clip.files.clone(),
            text: Some(clip.text.clone()),
            private: Some(clip.private.clone()),
        },
    );
    let pasted = ids(&c, 0);
    assert_eq!(pasted.len(), original.len() + 2);
    assert_eq!(&pasted[4..6], &original[0..2]);
    assert_eq!(c.m.playlists[0].selected(), vec![4, 5]);

    // Remove duplicates drops the later copies; undo brings them back.
    c.exec(&gfx, Cmd::RemoveDuplicates);
    assert_eq!(ids(&c, 0), original);
    c.exec(&gfx, Cmd::Undo);
    assert_eq!(ids(&c, 0), pasted);

    // Cut removes the selection (undoable) and fills the clipboard.
    c.exec(&gfx, Cmd::Cut);
    assert!(c.take_effects().clipboard.is_some());
    assert_eq!(ids(&c, 0), original);

    // Without the internal format the files are loaded in the background and
    // inserted at the paste position.
    c.m.playlists[0].click(2);
    c.paste(
        &gfx,
        lorem::app::controller::PasteData {
            files: vec![],
            text: Some("C:\\Music\\x.flac\r\nnot a path\r\nhttp://radio.invalid/live".into()),
            private: None,
        },
    );
    let load = c.take_effects().load;
    let id0 = c.m.playlists[0].file_id;
    assert_eq!(load.len(), 1);
    assert_eq!(load[0].0.len(), 2);
    assert_eq!(
        load[0].1,
        lorem::app::loader::AddMode::Insert {
            playlist: id0,
            at: 3
        }
    );

    // Explorer drops: accepted for folders, insertion line under the pointer,
    // the load request targets that gap; a drop on a tab appends there.
    let dir = std::env::temp_dir().join(format!("lorem-drop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let y = item_y(&c, 2) + 6;
    assert!(c.drop_enter(std::slice::from_ref(&dir), 700, y));
    assert_eq!(c.u.insert_mark, Some(3));
    assert!(c.drop_over(700, item_y(&c, 0) - 6));
    assert_eq!(c.u.insert_mark, Some(0));
    c.drop_files(&gfx, vec![dir.clone()], 700, item_y(&c, 0) - 6);
    assert_eq!(c.u.insert_mark, None);
    let load = c.take_effects().load;
    assert_eq!(
        load[0].1,
        lorem::app::loader::AddMode::Insert {
            playlist: id0,
            at: 0
        }
    );
    let jazz = c.m.playlists[2].file_id;
    let (tx, ty) = center(c.f.tabs[2]);
    assert!(c.drop_enter(std::slice::from_ref(&dir), tx, ty));
    c.drop_files(&gfx, vec![dir.clone()], tx, ty);
    let load = c.take_effects().load;
    assert_eq!(
        load[0].1,
        lorem::app::loader::AddMode::Insert {
            playlist: jazz,
            at: usize::MAX
        }
    );
    // Files that are neither audio, folders nor playlists are refused.
    let txt = dir.join("notes.txt");
    std::fs::write(&txt, "x").expect("txt");
    assert!(!c.drop_enter(&[txt], 700, y));
    c.drop_leave();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn export_writes_m3u8_with_relative_paths_and_pls() {
    let (_com, gfx) = setup();
    let mut c = controller(&gfx);
    let dir = std::env::temp_dir().join(format!("lorem-export-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let id = c.m.playlists[1].file_id;
    let n = c.m.playlists[1].len();
    let m3u = dir.join("late.m3u8");
    c.export_playlist(id, &m3u, 0).expect("m3u8");
    let text = std::fs::read_to_string(&m3u).expect("read");
    assert!(text.starts_with("#EXTM3U"));
    assert_eq!(text.matches("#EXTINF:").count(), n);
    let pls = dir.join("late.pls");
    c.export_playlist(id, &pls, 0).expect("pls by extension");
    let text = std::fs::read_to_string(&pls).expect("read");
    assert!(text.starts_with("[playlist]"));
    assert!(text.contains(&format!("NumberOfEntries={n}")));
    assert!(c.export_playlist(9999, &pls, 0).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

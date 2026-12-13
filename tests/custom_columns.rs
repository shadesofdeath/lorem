//! Faz 19 acceptance: user-defined columns (name, template, alignment) are
//! shown, sorted by their text, kept in `playlists.toml` across a restart and
//! removed from every layout when deleted. Everything is written to a temporary
//! folder, never to the real user profile.

use lorem::app::commands::Cmd;
use lorem::app::controller::{Controller, Persist};
use lorem::app::model::{Model, PlayStatus};
use lorem::config::Paths;
use lorem::playlist::columns::ColumnAlign;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::sys::window::{Mods, MouseButton};
use lorem::ui::state::{LayoutKind, UiState};
use lorem::ui::theme::{SystemTheme, ThemeMode};
use lorem::ui::widgets::listview::{self, Col};
use lorem::util::text::natural_cmp;
use std::path::PathBuf;

fn temp_home(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lorem-custom-columns-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("dir");
    d
}

fn new_controller(gfx: &Gfx, m: Model) -> Controller {
    let u = UiState::new(ThemeMode::Light, SystemTheme::default());
    let mut c = Controller::new(m, u);
    c.layout(gfx, 1280, 769);
    c.take_effects();
    c
}

fn click_header(c: &mut Controller, gfx: &Gfx, col: Col) {
    let cells = listview::layout_columns(c.f.header, c.u.columns(), c.u.scale);
    let (_, r) = cells
        .into_iter()
        .find(|(k, _)| *k == col)
        .expect("column shown");
    let (x, y) = (r.x + r.w / 2, r.y + r.h / 2);
    c.mouse_move(gfx, x, y, Mods::NONE);
    c.mouse_down(gfx, MouseButton::Left, x, y, Mods::NONE, false);
    c.mouse_up(gfx, MouseButton::Left, x, y, Mods::NONE);
}

/// The custom column's text of every item of the active playlist.
fn column_texts(c: &Controller, col: Col) -> Vec<String> {
    let p = c.m.active_playlist().expect("playlist");
    p.items
        .iter()
        .map(|id| {
            let t = c.m.store.get(*id).expect("track");
            listview::cell_text_with(col, t, &c.u.custom)
        })
        .collect()
}

#[test]
fn custom_columns_show_sort_and_survive_a_restart() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let home = temp_home("restart");
    let paths = Paths::for_dir(&home);
    paths.ensure();

    let mut c = new_controller(&gfx, Model::demo(PlayStatus::Playing));
    c.set_persist(Persist::new(paths.clone()));
    c.take_effects();
    assert!(c.u.custom.is_empty());
    assert!(c.save_custom_column(
        None,
        "Album · Year",
        "{album}[ ({date:year})]",
        ColumnAlign::Right,
    ));
    let id = c.u.custom.iter().next().map(|c| c.def.id).expect("column");
    let col = Col::Custom(id);
    // A new column is shown at the end of the current layout (A) only.
    assert_eq!(c.u.cols_a.last().map(|s| s.col), Some(col));
    assert!(!c.u.cols_b.iter().any(|s| s.col == col));
    assert_eq!(listview::col_label(col, &c.u.custom), "Album · Year");
    assert_eq!(
        listview::col_align(col, &c.u.custom),
        lorem::sys::d2d::Align::Right
    );
    let texts = column_texts(&c, col);
    assert!(texts.iter().all(|t| !t.is_empty()), "{texts:?}");
    assert!(texts.iter().any(|t| t.ends_with(')')), "{texts:?}");

    // A header click sorts by the column's text (natural order), a second one
    // descending; the sort mark names the column.
    click_header(&mut c, &gfx, col);
    let sorted = column_texts(&c, col);
    assert!(
        sorted
            .windows(2)
            .all(|w| natural_cmp(&w[0].to_lowercase(), &w[1].to_lowercase()).is_le()),
        "{sorted:?}"
    );
    let key = format!("custom:{id}");
    assert_eq!(
        c.m.active_playlist().and_then(|p| p.sort.clone()),
        Some((key.clone(), false))
    );
    click_header(&mut c, &gfx, col);
    assert_eq!(
        c.m.active_playlist().and_then(|p| p.sort.clone()),
        Some((key.clone(), true))
    );

    // Editing changes the definition in place; the layout keeps the column.
    assert!(c.save_custom_column(Some(id), "Year", "{date:year}", ColumnAlign::Center));
    assert_eq!(c.u.custom.len(), 1);
    assert_eq!(listview::col_label(col, &c.u.custom), "Year");
    assert_eq!(c.u.cols_a.iter().filter(|s| s.col == col).count(), 1);
    // Unusable input changes nothing.
    assert!(!c.save_custom_column(None, "  ", "{title}", ColumnAlign::Left));
    assert!(!c.save_custom_column(Some(999), "Gone", "{title}", ColumnAlign::Left));
    assert_eq!(c.u.custom.len(), 1);

    c.save_playlists(true);
    let toml = std::fs::read_to_string(paths.playlists_dir().join("playlists.toml"))
        .expect("playlists.toml");
    assert!(toml.contains("[[custom_column]]"), "{toml}");
    assert!(toml.contains(&format!("key = \"{key}\"")), "{toml}");
    let cols = c.u.cols_a.clone();

    // ----- a fresh controller restores the column and the layout -----
    let mut c = new_controller(&gfx, Model::new());
    c.set_persist(Persist::new(paths.clone()));
    assert_eq!(c.restore_playlists(), None);
    c.layout(&gfx, 1280, 769);
    assert_eq!(c.u.cols_a, cols);
    let def = &c.u.custom.get(id).expect("restored").def;
    assert_eq!(
        (def.name.as_str(), def.template.as_str(), def.align),
        ("Year", "{date:year}", ColumnAlign::Center)
    );

    // Toggling hides and shows it again (at the end); in layout B too.
    c.exec(&gfx, Cmd::ToggleCustomColumn(id));
    assert!(!c.u.cols_a.iter().any(|s| s.col == col));
    c.exec(&gfx, Cmd::ToggleCustomColumn(id));
    assert_eq!(c.u.cols_a.last().map(|s| s.col), Some(col));
    c.u.layout = LayoutKind::Advanced;
    c.exec(&gfx, Cmd::ToggleCustomColumn(id));
    assert_eq!(c.u.cols_b.last().map(|s| s.col), Some(col));
    c.u.layout = LayoutKind::Classic;

    // Deleting removes it from both layouts and forgets the sort mark.
    if let Some(p) = c.m.playlists.get_mut(0) {
        p.sort = Some((key.clone(), false));
    }
    c.exec(&gfx, Cmd::DeleteCustomColumn(id));
    assert!(c.u.custom.is_empty());
    assert!(!c.u.cols_a.iter().any(|s| s.col == col));
    assert!(!c.u.cols_b.iter().any(|s| s.col == col));
    assert_eq!(c.m.playlists[0].sort, None);
    c.save_playlists(true);
    let toml = std::fs::read_to_string(paths.playlists_dir().join("playlists.toml"))
        .expect("playlists.toml");
    assert!(!toml.contains("custom"), "{toml}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_layout_entry_for_an_undefined_column_is_dropped() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let home = temp_home("undefined");
    let paths = Paths::for_dir(&home);
    paths.ensure();
    std::fs::create_dir_all(paths.playlists_dir()).expect("dir");
    std::fs::write(
        paths.playlists_dir().join("playlists.toml"),
        "version = 1\nactive = 0\ncolumns_a = [\n    { key = \"title\", width = 120 },\n    \
         { key = \"custom:4\", width = 90 },\n    { key = \"custom:5\", width = 90 },\n]\n\n\
         [[custom_column]]\nid = 5\nname = \"Codec\"\ntemplate = \"{codec:lower}\"\n\n\
         [[playlist]]\nname = \"Default\"\nfile = 1\n",
    )
    .expect("write");
    let mut c = new_controller(&gfx, Model::new());
    c.set_persist(Persist::new(paths.clone()));
    assert_eq!(c.restore_playlists(), None);
    let keys: Vec<String> =
        c.u.cols_a
            .iter()
            .map(|s| s.col.key().into_owned())
            .collect();
    assert_eq!(keys, ["title", "custom:5"]);
    let _ = std::fs::remove_dir_all(&home);
}

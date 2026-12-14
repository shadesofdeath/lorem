//! Menu customization (Faz 41): the items of the menu bar's menus and of the
//! playlist row menu that Preferences › Display › Menus can hide, by stable
//! id (`file.add_location`, `row.convert`; `[menus] hidden` in
//! `config.toml`). A hidden item leaves its menu only: its shortcut still
//! runs the command (shortcuts go through the key map, never the menus).
//! Separators around hidden items collapse (none doubled, first or last),
//! Preferences… and the way back to this page (View › Toolbar, View ›
//! Customize toolbar…) cannot be hidden, and a menu always keeps an item.
//! Submenus are hidden as a whole; plugin commands are added after this.

use super::commands::Cmd;
use super::menus;
use crate::i18n::{self, Lang};
use crate::ui::menu::{Action, Item, Menu};

/// How an entry is found in a built menu: by its command, or a submenu by
/// its label (the locale key it is built from).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Cmd(Cmd),
    Sub,
}

/// A top-level item of a customizable menu.
#[derive(Copy, Clone, Debug)]
pub struct Entry {
    pub id: &'static str,
    /// Locale key of its label in the menu.
    pub label: &'static str,
    pub key: Key,
    /// Never hidden.
    pub protected: bool,
    /// Only in the menu in some states (the row menu's Quick tag, with
    /// presets): it does not count as the item a menu keeps.
    pub conditional: bool,
}

const fn cmd(id: &'static str, label: &'static str, cmd: Cmd) -> Entry {
    Entry {
        id,
        label,
        key: Key::Cmd(cmd),
        protected: false,
        conditional: false,
    }
}

const fn sub(id: &'static str, label: &'static str) -> Entry {
    Entry {
        id,
        label,
        key: Key::Sub,
        protected: false,
        conditional: false,
    }
}

const fn protected(e: Entry) -> Entry {
    Entry {
        protected: true,
        ..e
    }
}

const fn conditional(e: Entry) -> Entry {
    Entry {
        conditional: true,
        ..e
    }
}

/// A customizable menu: a menu of the menu bar (0 File … 5 Help) or the
/// playlist row menu.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Which {
    Bar(usize),
    Row,
}

/// The customizable menus in the order of the Preferences tree, with the
/// locale key of their name.
pub const MENUS: [(Which, &str); 7] = [
    (Which::Bar(0), "menu.file.title"),
    (Which::Bar(1), "menu.edit.title"),
    (Which::Bar(2), "menu.view.title"),
    (Which::Bar(3), "menu.playback.title"),
    (Which::Bar(4), "menu.library.title"),
    (Which::Bar(5), "menu.help.title"),
    (Which::Row, "prefs.menus.row_menu"),
];

const FILE: &[Entry] = &[
    cmd("file.open", "menu.file.open", Cmd::Open),
    cmd("file.add_files", "menu.file.add_files", Cmd::AddFiles),
    cmd("file.add_folder", "menu.file.add_folder", Cmd::AddFolder),
    cmd(
        "file.add_location",
        "menu.file.add_location",
        Cmd::AddLocation,
    ),
    cmd("file.new_playlist", "menu.new_playlist", Cmd::NewPlaylist),
    cmd(
        "file.load_playlist",
        "menu.file.load_playlist",
        Cmd::LoadPlaylist,
    ),
    cmd(
        "file.save_playlist",
        "menu.file.save_playlist",
        Cmd::SavePlaylist,
    ),
    protected(cmd(
        "file.preferences",
        "menu.file.preferences",
        Cmd::Preferences,
    )),
    cmd("file.exit", "menu.file.exit", Cmd::Exit),
];

const EDIT: &[Entry] = &[
    cmd("edit.undo", "menu.edit.undo", Cmd::Undo),
    cmd("edit.redo", "menu.edit.redo", Cmd::Redo),
    cmd("edit.cut", "menu.edit.cut", Cmd::Cut),
    cmd("edit.copy", "menu.copy", Cmd::Copy),
    cmd("edit.paste", "menu.edit.paste", Cmd::Paste),
    cmd("edit.select_all", "menu.edit.select_all", Cmd::SelectAll),
    cmd(
        "edit.invert_selection",
        "menu.edit.invert_selection",
        Cmd::InvertSelection,
    ),
    cmd("edit.remove", "menu.edit.remove", Cmd::Remove),
    cmd("edit.crop", "menu.edit.crop", Cmd::Crop),
    cmd("edit.remove_dead", "menu.edit.remove_dead", Cmd::RemoveDead),
    cmd(
        "edit.remove_duplicates",
        "menu.edit.remove_duplicates",
        Cmd::RemoveDuplicates,
    ),
    sub("edit.sort", "menu.edit.sort"),
    sub("edit.quick_tags", "menu.edit.quick_tags"),
];

const VIEW: &[Entry] = &[
    sub("view.layout", "menu.view.layout"),
    sub("view.theme", "menu.view.theme"),
    cmd("view.lyrics", "menu.view.lyrics", Cmd::Lyrics),
    cmd("view.mini_player", "menu.view.mini_player", Cmd::MiniPlayer),
    protected(cmd(
        "view.toolbar",
        "menu.view.toolbar",
        Cmd::ToolbarVisible,
    )),
    cmd("view.status_bar", "menu.view.status_bar", Cmd::StatusBar),
    cmd(
        "view.waveform_seekbar",
        "menu.view.waveform_seekbar",
        Cmd::WaveformSeekbar,
    ),
    cmd("view.album_grid", "menu.view.album_grid", Cmd::AlbumGrid),
    cmd(
        "view.playlist_manager",
        "menu.view.playlist_manager",
        Cmd::PlaylistManager,
    ),
    cmd(
        "view.always_on_top",
        "menu.view.always_on_top",
        Cmd::AlwaysOnTop,
    ),
    protected(cmd(
        "view.customize_toolbar",
        "menu.view.customize_toolbar",
        Cmd::CustomizeToolbar,
    )),
];

const PLAYBACK: &[Entry] = &[
    cmd("playback.play", "menu.play", Cmd::Play),
    cmd("playback.pause", "menu.playback.pause", Cmd::Pause),
    cmd("playback.stop", "menu.stop", Cmd::Stop),
    cmd("playback.previous", "menu.previous", Cmd::Previous),
    cmd("playback.next", "menu.next", Cmd::Next),
    cmd("playback.random", "menu.playback.random", Cmd::Random),
    sub("playback.order", "menu.playback.order"),
    cmd(
        "playback.artist_radio",
        "menu.playback.artist_radio",
        Cmd::ArtistRadio,
    ),
    sub("playback.stop_after", "menu.playback.stop_after"),
    cmd(
        "playback.cursor_follows",
        "menu.playback.cursor_follows",
        Cmd::CursorFollowsPlayback,
    ),
    sub("playback.sleep", "menu.playback.sleep"),
    sub("playback.chapters", "menu.playback.chapters"),
    sub("playback.speed", "menu.playback.speed"),
    cmd(
        "playback.equalizer",
        "menu.playback.equalizer",
        Cmd::Equalizer,
    ),
    cmd(
        "playback.parametric_eq",
        "menu.playback.parametric_eq",
        Cmd::ParametricEq,
    ),
    cmd(
        "playback.crossfeed",
        "menu.playback.crossfeed",
        Cmd::Crossfeed,
    ),
    cmd(
        "playback.dsp_manager",
        "menu.playback.dsp_manager",
        Cmd::DspManager,
    ),
    sub("playback.output_device", "menu.playback.output_device"),
    cmd(
        "playback.exclusive",
        "menu.playback.exclusive",
        Cmd::Exclusive,
    ),
    sub("playback.seek", "menu.playback.seek"),
    sub("playback.ab_loop", "menu.playback.ab_loop"),
    // Faz 39: one item, or a submenu of drives (found by its first command).
    cmd(
        "playback.play_cd",
        "menu.playback.play_cd_menu",
        Cmd::PlayCd(0),
    ),
];

const LIBRARY: &[Entry] = &[
    cmd("library.search", "menu.library.search", Cmd::LibrarySearch),
    cmd("library.radio", "menu.library.radio", Cmd::RadioBrowser),
    cmd("library.rescan", "menu.library.rescan", Cmd::Rescan),
    cmd(
        "library.configure",
        "menu.library.configure",
        Cmd::ConfigureFolders,
    ),
    cmd(
        "library.health_center",
        "menu.library.health_center",
        Cmd::HealthCenter,
    ),
    cmd(
        "library.statistics",
        "menu.library.statistics",
        Cmd::ListeningStats,
    ),
    cmd(
        "library.organize",
        "menu.library.organize",
        Cmd::OrganizeLibrary,
    ),
    sub("library.smart", "menu.library.smart"),
    sub("library.replaygain", "menu.replaygain.title"),
    sub("library.tagging", "menu.tagging.title"),
    sub("library.lyrics", "menu.lyrics.title"),
    cmd("library.rip_cd", "menu.library.rip_cd_menu", Cmd::RipCd(0)),
];

const HELP: &[Entry] = &[
    cmd(
        "help.check_updates",
        "menu.help.check_updates",
        Cmd::CheckUpdates,
    ),
    cmd("help.about", "menu.help.about", Cmd::About),
];

const ROW: &[Entry] = &[
    cmd("row.play", "menu.play", Cmd::PlayFocused),
    cmd(
        "row.add_to_queue",
        "menu.context.add_to_queue",
        Cmd::AddToQueue,
    ),
    cmd(
        "row.artist_radio",
        "menu.context.artist_radio",
        Cmd::ArtistRadioSelection,
    ),
    cmd("row.remove", "menu.context.remove", Cmd::Remove),
    cmd(
        "row.show_in_explorer",
        "menu.context.show_in_explorer",
        Cmd::ShowInExplorer,
    ),
    sub("row.send_to", "menu.context.send_to"),
    sub("row.rating", "menu.context.rating"),
    sub("row.replaygain", "menu.replaygain.title"),
    sub("row.tagging", "menu.tagging.title"),
    conditional(sub("row.quick_tag", "menu.context.quick_tag")),
    sub("row.lyrics", "menu.lyrics.title"),
    cmd("row.convert", "menu.context.convert", Cmd::Convert),
    cmd("row.organize", "menu.context.organize", Cmd::Organize),
    cmd("row.properties", "menu.context.properties", Cmd::Properties),
];

/// The entries of menu `w`, in menu order.
pub fn entries(w: Which) -> &'static [Entry] {
    match w {
        Which::Bar(0) => FILE,
        Which::Bar(1) => EDIT,
        Which::Bar(2) => VIEW,
        Which::Bar(3) => PLAYBACK,
        Which::Bar(4) => LIBRARY,
        Which::Bar(_) => HELP,
        Which::Row => ROW,
    }
}

/// The entry with id `id` (spaces around it and ASCII case ignored).
pub fn entry(id: &str) -> Option<&'static Entry> {
    let id = id.trim();
    MENUS
        .iter()
        .flat_map(|(w, _)| entries(*w).iter())
        .find(|e| e.id.eq_ignore_ascii_case(id))
}

/// The menu entry `id` is in.
pub fn menu_of(id: &str) -> Option<Which> {
    let e = entry(id)?;
    MENUS
        .iter()
        .map(|(w, _)| *w)
        .find(|w| entries(*w).iter().any(|x| x.id == e.id))
}

/// The name of menu `w` in `lang`, without access keys.
pub fn menu_name(lang: Lang, w: Which) -> String {
    let key = MENUS.iter().find(|(m, _)| *m == w).map_or("", |(_, k)| *k);
    menus::plain_label(i18n::text_in(lang, key))
}

/// The entry's label in `lang`, without access keys.
pub fn label(lang: Lang, e: &Entry) -> String {
    menus::plain_label(i18n::text_in(lang, e.label))
}

fn is_hidden(hidden: &[String], id: &str) -> bool {
    hidden.iter().any(|h| h.trim().eq_ignore_ascii_case(id))
}

/// For each menu whose every item counted would be hidden: the id of its
/// last such item, which stays (the `[menus]` check).
pub fn emptied(hidden: &[&str]) -> Vec<&'static str> {
    let hidden: Vec<String> = hidden.iter().map(|s| s.to_string()).collect();
    MENUS
        .iter()
        .filter_map(|(w, _)| {
            let counted: Vec<&Entry> = entries(*w).iter().filter(|e| !e.conditional).collect();
            let all = counted
                .iter()
                .all(|e| !e.protected && is_hidden(&hidden, e.id));
            counted.last().filter(|_| all).map(|e| e.id)
        })
        .collect()
}

/// Whether item `id` may be hidden now (the Preferences checkbox is
/// enabled): not a protected item, and not the last shown item of its menu.
pub fn can_hide(id: &str, hidden: &[String]) -> bool {
    let (Some(e), Some(w)) = (entry(id), menu_of(id)) else {
        return false;
    };
    if e.protected {
        return false;
    }
    if is_hidden(hidden, e.id) {
        return true;
    }
    entries(w)
        .iter()
        .filter(|x| !x.conditional && x.id != e.id)
        .any(|x| x.protected || !is_hidden(hidden, x.id))
}

/// The catalog entry of a built menu's item, if it is one. A submenu no
/// entry names is the command entry of its first item: the audio CD items
/// (Faz 39) become a submenu of drives when there are several.
fn entry_of(entries: &'static [Entry], item: &Item) -> Option<&'static Entry> {
    match &item.action {
        Action::Cmd(c) => entries.iter().find(|e| e.key == Key::Cmd(*c)),
        Action::Submenu(sub) => entries
            .iter()
            .find(|e| e.key == Key::Sub && menus::tx(e.label) == item.label)
            .or_else(|| match sub.items.first().map(|f| &f.action) {
                Some(Action::Cmd(c)) => entries.iter().find(|e| e.key == Key::Cmd(*c)),
                _ => None,
            }),
        Action::Separator => None,
    }
}

/// Menu `w` without its hidden items (`hidden`: `[menus] hidden`), the
/// separators collapsed. Unchanged while nothing is hidden. Protected items
/// stay, and a menu left without items keeps its last one.
pub fn apply(menu: Menu, w: Which, hidden: &[String]) -> Menu {
    if hidden.is_empty() {
        return menu;
    }
    let list = entries(w);
    let keep: Vec<bool> = menu
        .items
        .iter()
        .map(|item| match entry_of(list, item) {
            Some(e) => e.protected || !is_hidden(hidden, e.id),
            None => true,
        })
        .collect();
    let mut keep = keep;
    let shown = menu
        .items
        .iter()
        .zip(&keep)
        .any(|(i, k)| *k && !i.is_separator());
    if !shown {
        if let Some(last) = menu.items.iter().rposition(|i| !i.is_separator()) {
            keep[last] = true;
        }
    }
    let mut items: Vec<Item> = Vec::with_capacity(menu.items.len());
    for (item, k) in menu.items.into_iter().zip(keep) {
        if !k {
            continue;
        }
        if item.is_separator() && items.last().is_none_or(Item::is_separator) {
            continue;
        }
        items.push(item);
    }
    if items.last().is_some_and(Item::is_separator) {
        items.pop();
    }
    Menu::new(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::commands::KeyMap;
    use crate::app::menus::{in_lang, menubar, row_context, MenuEnv};
    use crate::app::model::{Model, PlayStatus};
    use crate::ui::state::UiState;
    use crate::ui::theme::{SystemTheme, ThemeMode};

    fn env<'a>(m: &'a Model, u: &'a UiState, keys: &'a KeyMap, quick: &'a [String]) -> MenuEnv<'a> {
        MenuEnv {
            m,
            u,
            keys,
            always_on_top: false,
            exclusive: false,
            crossfeed: false,
            devices: &[],
            device: None,
            asio: &[],
            asio_device: None,
            can_undo: true,
            can_redo: true,
            lyrics_visible: false,
            sleep_left_ms: None,
            quick_tags: quick,
        }
    }

    fn build(w: Which, e: &MenuEnv) -> Menu {
        match w {
            Which::Bar(i) => menubar(i, e),
            Which::Row => row_context(e),
        }
    }

    /// Every top-level item of every customizable menu is an entry, in the
    /// same order, in both languages (with the conditional Quick tag).
    #[test]
    fn the_catalog_matches_the_menus() {
        let m = Model::demo(PlayStatus::Playing);
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let keys = KeyMap::defaults();
        let quick = vec!["Calm".to_string()];
        let e = env(&m, &u, &keys, &quick);
        for lang in [Lang::En, Lang::Tr] {
            for (w, _) in MENUS {
                let menu = in_lang(lang, || build(w, &e));
                let found: Vec<&str> = in_lang(lang, || {
                    menu.items
                        .iter()
                        .filter(|i| !i.is_separator())
                        .map(|i| entry_of(entries(w), i).map_or("?", |e| e.id))
                        .collect()
                });
                let ids: Vec<&str> = entries(w).iter().map(|e| e.id).collect();
                assert_eq!(found, ids, "{lang:?} {w:?}");
            }
        }
        // Ids are unique across menus and start with their menu's name.
        let mut all: Vec<&str> = Vec::new();
        for (w, _) in MENUS {
            let prefix = match w {
                Which::Bar(i) => ["file", "edit", "view", "playback", "library", "help"][i],
                Which::Row => "row",
            };
            for e in entries(w) {
                assert!(e.id.starts_with(&format!("{prefix}.")), "{}", e.id);
                assert!(!all.contains(&e.id), "{}", e.id);
                all.push(e.id);
                assert_eq!(menu_of(e.id), Some(w));
            }
        }
        assert_eq!(entry(" FILE.Open ").map(|e| e.id), Some("file.open"));
        assert!(entry("file.nothing").is_none());
    }

    /// The audio CD items (Faz 39) hide also as a submenu of drives.
    #[test]
    fn cd_drive_submenus_hide_like_their_item() {
        let m = Model::demo(PlayStatus::Playing);
        let mut u = UiState::new(ThemeMode::Light, SystemTheme::default());
        u.cd_drives = vec!['D', 'F'];
        let keys = KeyMap::defaults();
        let e = env(&m, &u, &keys, &[]);
        let hidden = vec!["playback.play_cd".to_string(), "library.rip_cd".to_string()];
        for (w, id) in [
            (Which::Bar(3), "playback.play_cd"),
            (Which::Bar(4), "library.rip_cd"),
        ] {
            let menu = in_lang(Lang::En, || build(w, &e));
            let last = menu.items.last().expect("an item");
            assert!(
                matches!(last.action, Action::Submenu(_)),
                "{id}: drive submenu"
            );
            assert_eq!(entry_of(entries(w), last).map(|e| e.id), Some(id));
            let shown = apply(menu, w, &hidden);
            assert!(shown
                .items
                .iter()
                .all(|i| entry_of(entries(w), i).is_none_or(|e| e.id != id)));
            assert!(!shown.items.last().is_some_and(Item::is_separator), "{id}");
        }
    }

    fn check_shape(menu: &Menu, what: &str) {
        let items = &menu.items;
        assert!(items.iter().any(|i| !i.is_separator()), "{what}: empty");
        assert!(
            !items.first().is_some_and(Item::is_separator),
            "{what}: leading"
        );
        assert!(
            !items.last().is_some_and(Item::is_separator),
            "{what}: trailing"
        );
        for pair in items.windows(2) {
            assert!(
                !(pair[0].is_separator() && pair[1].is_separator()),
                "{what}: doubled"
            );
        }
    }

    #[test]
    fn hidden_items_leave_and_separators_collapse() {
        let m = Model::demo(PlayStatus::Playing);
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let keys = KeyMap::defaults();
        let e = env(&m, &u, &keys, &[]);
        let file = in_lang(Lang::En, || menubar(0, &e));
        assert_eq!(apply(file.clone(), Which::Bar(0), &[]).items, file.items);
        // The playlist group gone: one separator between Add location and
        // Preferences.
        let hidden: Vec<String> = [
            "file.new_playlist",
            "file.load_playlist",
            "file.save_playlist",
        ]
        .map(String::from)
        .to_vec();
        let f = apply(file.clone(), Which::Bar(0), &hidden);
        check_shape(&f, "file");
        assert_eq!(f.items.len(), file.items.len() - 4);
        assert!(f
            .items
            .iter()
            .all(|i| i.action != Action::Cmd(Cmd::NewPlaylist)));
        // Preferences… cannot be hidden.
        let all: Vec<String> = FILE.iter().map(|e| e.id.to_string()).collect();
        let f = apply(file, Which::Bar(0), &all);
        check_shape(&f, "file");
        assert_eq!(f.items.len(), 1);
        assert_eq!(f.items[0].action, Action::Cmd(Cmd::Preferences));
        // Help with both items hidden keeps its last one.
        let help = in_lang(Lang::En, || menubar(5, &e));
        let h = apply(
            help,
            Which::Bar(5),
            &["help.about".into(), "help.check_updates".into()],
        );
        assert_eq!(h.items.len(), 1);
        assert_eq!(h.items[0].action, Action::Cmd(Cmd::About));
        // A submenu goes as a whole.
        let row = in_lang(Lang::En, || row_context(&e));
        let r = in_lang(Lang::En, || {
            apply(
                row,
                Which::Row,
                &["row.send_to".into(), "row.properties".into()],
            )
        });
        check_shape(&r, "row");
        let send = in_lang(Lang::En, || menus::tx("menu.context.send_to"));
        assert!(r.items.iter().all(|i| i.label != send));
    }

    #[test]
    fn protected_and_last_items_cannot_be_hidden() {
        assert!(!can_hide("file.preferences", &[]));
        assert!(!can_hide("view.toolbar", &[]));
        assert!(!can_hide("view.customize_toolbar", &[]));
        assert!(can_hide("file.exit", &[]));
        assert!(!can_hide("no.such", &[]));
        let hidden = vec!["help.about".to_string()];
        assert!(!can_hide("help.check_updates", &hidden));
        // Shown again first, then the other one can go.
        assert!(can_hide("help.about", &hidden));
        // The row menu's Quick tag does not count as the kept item.
        let all_but_quick: Vec<String> = ROW
            .iter()
            .filter(|e| e.id != "row.properties" && !e.conditional)
            .map(|e| e.id.to_string())
            .collect();
        assert!(!can_hide("row.properties", &all_but_quick));
        let ids: Vec<&str> = ["help.about", "help.check_updates", "file.exit"].to_vec();
        assert_eq!(emptied(&ids), ["help.about"]);
        assert!(emptied(&["file.open"]).is_empty());
    }

    /// Small deterministic generator (xorshift) for the property tests.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    /// Any hidden subset: every menu keeps an item, no separator is doubled,
    /// first or last, protected items stay, hidden ones are gone and the
    /// access keys stay unique, in both languages.
    #[test]
    fn any_hidden_subset_keeps_menus_well_formed() {
        let m = Model::demo(PlayStatus::Playing);
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let keys = KeyMap::defaults();
        let quick = vec!["Calm".to_string()];
        let e = env(&m, &u, &keys, &quick);
        let all: Vec<&'static Entry> = MENUS.iter().flat_map(|(w, _)| entries(*w).iter()).collect();
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for round in 0..200 {
            let rate = 1 + round % 7;
            let hidden: Vec<String> = all
                .iter()
                .filter(|_| rng.next() % 8 < rate as u64)
                .map(|e| e.id.to_string())
                .collect();
            for lang in [Lang::En, Lang::Tr] {
                for (w, _) in MENUS {
                    let menu = in_lang(lang, || apply(build(w, &e), w, &hidden));
                    let what = format!("{lang:?} {w:?} {hidden:?}");
                    check_shape(&menu, &what);
                    crate::app::menus::tests::check_unique(&menu, lang, &what);
                    in_lang(lang, || {
                        for item in &menu.items {
                            if let Some(x) = entry_of(entries(w), item) {
                                let kept_anyway = x.protected || menu.items.len() == 1;
                                assert!(
                                    kept_anyway || !is_hidden(&hidden, x.id),
                                    "{what}: {}",
                                    x.id
                                );
                            }
                        }
                        for x in entries(w).iter().filter(|x| x.protected) {
                            assert!(
                                menu.items
                                    .iter()
                                    .any(|i| entry_of(entries(w), i).is_some_and(|f| f.id == x.id)),
                                "{what}: {} missing",
                                x.id
                            );
                        }
                    });
                }
            }
        }
    }
}

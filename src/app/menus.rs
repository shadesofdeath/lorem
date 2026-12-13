//! Menu contents (§6.1 menu bar, §6.4 row context menu, combos, tabs, header, art).

use super::commands::{Cmd, KeyMap};
use super::model::{Model, Order, PlayStatus};
use crate::ui::menu::{Item, Menu};
use crate::ui::state::{LayoutKind, UiState};
use crate::ui::theme::ThemeMode;
use crate::ui::widgets::listview::Col;

/// What the menus need to know besides the model.
pub struct MenuEnv<'a> {
    pub m: &'a Model,
    pub u: &'a UiState,
    pub keys: &'a KeyMap,
    pub always_on_top: bool,
    pub exclusive: bool,
    /// Output device names (index = `Cmd::OutputDevice`), `None` selected = follow default.
    pub devices: &'a [String],
    pub device: Option<usize>,
    pub can_undo: bool,
    pub can_redo: bool,
    pub lyrics_visible: bool,
}

/// What the lyrics commands can act on: the panel's track (§13.4).
fn lyrics_state(e: &MenuEnv) -> (bool, bool) {
    use crate::ui::lyrics::Content;
    let l = &e.u.lyrics;
    (l.track != 0, l.track != 0 && l.content == Content::Text)
}

impl MenuEnv<'_> {
    fn item(&self, label: &str, cmd: Cmd) -> Item {
        Item::cmd(label, cmd).key(self.keys.label_for(cmd))
    }
}

pub fn menubar(i: usize, e: &MenuEnv) -> Menu {
    match i {
        0 => file(e),
        1 => edit(e),
        2 => view(e),
        3 => playback(e),
        4 => library(e),
        _ => help(e),
    }
}

fn file(e: &MenuEnv) -> Menu {
    Menu::new(vec![
        e.item("&Open\u{2026}", Cmd::Open),
        e.item("&Add files\u{2026}", Cmd::AddFiles),
        e.item("Add fol&der\u{2026}", Cmd::AddFolder),
        e.item("Add &location\u{2026}", Cmd::AddLocation),
        Item::sep(),
        e.item("&New playlist", Cmd::NewPlaylist),
        e.item("Load pla&ylist\u{2026}", Cmd::LoadPlaylist),
        e.item("&Save playlist\u{2026}", Cmd::SavePlaylist),
        Item::sep(),
        e.item("&Preferences\u{2026}", Cmd::Preferences),
        Item::sep(),
        e.item("E&xit", Cmd::Exit),
    ])
}

fn has_selection(m: &Model) -> bool {
    m.active_playlist()
        .map(|p| p.selected_count() > 0)
        .unwrap_or(false)
}

/// The row menu's track (focused, else first selected) is the lyrics panel's.
fn focus_is_lyrics(e: &MenuEnv) -> bool {
    let id = e.m.active_playlist().and_then(|p| {
        let i = p
            .focus
            .filter(|&i| p.is_selected(i))
            .or_else(|| p.first_selected())?;
        p.items.get(i).copied()
    });
    id.is_some_and(|id| id == e.u.lyrics.track)
}

fn editable(m: &Model) -> bool {
    m.active_playlist()
        .map(|p| !p.is_read_only())
        .unwrap_or(false)
}

fn edit(e: &MenuEnv) -> Menu {
    let sel = has_selection(e.m);
    let ed = editable(e.m);
    let nonempty =
        e.m.active_playlist()
            .map(|p| !p.is_empty())
            .unwrap_or(false);
    let sort = Menu::new(vec![
        e.item("By &artist", Cmd::SortArtist),
        e.item("By a&lbum", Cmd::SortAlbum),
        e.item("By &title", Cmd::SortTitle),
        e.item("By track &number", Cmd::SortTrackNumber),
        e.item("By file &path", Cmd::SortPath),
        e.item("&Randomize", Cmd::SortRandomize),
        e.item("R&everse", Cmd::SortReverse),
    ]);
    Menu::new(vec![
        e.item("&Undo", Cmd::Undo).enabled(e.can_undo),
        e.item("&Redo", Cmd::Redo).enabled(e.can_redo),
        Item::sep(),
        e.item("Cu&t", Cmd::Cut).enabled(sel && ed),
        e.item("&Copy", Cmd::Copy).enabled(sel),
        e.item("&Paste", Cmd::Paste).enabled(ed),
        Item::sep(),
        e.item("Select &all", Cmd::SelectAll).enabled(nonempty),
        e.item("&Invert selection", Cmd::InvertSelection)
            .enabled(nonempty),
        Item::sep(),
        e.item("Re&move", Cmd::Remove).enabled(sel && ed),
        e.item("Cr&op", Cmd::Crop).enabled(sel && ed),
        e.item("Remove &dead items", Cmd::RemoveDead)
            .enabled(nonempty && ed),
        e.item("Remove d&uplicates", Cmd::RemoveDuplicates)
            .enabled(nonempty && ed),
        Item::sep(),
        Item::sub("&Sort", sort).enabled(nonempty && ed),
    ])
}

fn view(e: &MenuEnv) -> Menu {
    let layout = Menu::new(vec![
        e.item("&Classic", Cmd::LayoutClassic)
            .checked(e.u.layout == LayoutKind::Classic),
        e.item("&Advanced", Cmd::LayoutAdvanced)
            .checked(e.u.layout == LayoutKind::Advanced),
    ]);
    let theme = Menu::new(vec![
        e.item("Follow &system", Cmd::ThemeSystem)
            .checked(e.u.theme_mode == ThemeMode::System),
        e.item("&Light", Cmd::ThemeLight)
            .checked(e.u.theme_mode == ThemeMode::Light),
        e.item("&Dark", Cmd::ThemeDark)
            .checked(e.u.theme_mode == ThemeMode::Dark),
    ]);
    Menu::new(vec![
        Item::sub("&Layout", layout),
        Item::sub("&Theme", theme),
        Item::sep(),
        e.item("L&yrics", Cmd::Lyrics).checked(e.lyrics_visible),
        e.item("Status &bar", Cmd::StatusBar)
            .checked(e.u.status_visible),
        e.item("Always on &top", Cmd::AlwaysOnTop)
            .checked(e.always_on_top),
    ])
}

fn playback(e: &MenuEnv) -> Menu {
    let m = e.m;
    let stopped = m.status == PlayStatus::Stopped;
    let empty = m.active_playlist().map(|p| p.is_empty()).unwrap_or(true);
    let idle_empty = stopped && empty;
    let order = order_menu(m.order, e);
    let speeds = [
        (75u16, "0.75\u{00D7}"),
        (100, "1.00\u{00D7}"),
        (125, "1.25\u{00D7}"),
        (150, "1.50\u{00D7}"),
    ];
    let cur = (m.speed * 100.0).round() as u16;
    let mut speed_items: Vec<Item> = speeds
        .iter()
        .map(|(p, l)| e.item(l, Cmd::Speed(*p)).checked(cur == *p))
        .collect();
    let custom = !speeds.iter().any(|(p, _)| *p == cur);
    speed_items.push(e.item("&Custom\u{2026}", Cmd::SpeedCustom).checked(custom));
    let mut dev_items = vec![e
        .item("Follow &default", Cmd::OutputDefault)
        .checked(e.device.is_none())];
    for (i, name) in e.devices.iter().enumerate() {
        let label = name.replace('&', "&&");
        dev_items.push(
            e.item(&label, Cmd::OutputDevice(i as u16))
                .checked(e.device == Some(i)),
        );
    }
    let seek_ok = !stopped
        && m.now
            .as_ref()
            .map(|n| !n.info.is_stream() && n.duration_ms > 0)
            .unwrap_or(false);
    Menu::new(vec![
        e.item("&Play", Cmd::Play).enabled(!idle_empty),
        e.item("P&ause", Cmd::Pause).enabled(!stopped),
        e.item("&Stop", Cmd::Stop).enabled(!stopped),
        e.item("Pre&vious", Cmd::Previous).enabled(!idle_empty),
        e.item("&Next", Cmd::Next).enabled(!idle_empty),
        e.item("&Random", Cmd::Random).enabled(!idle_empty),
        Item::sep(),
        Item::sub("&Order", order),
        Item::sep(),
        e.item("Stop &after current", Cmd::StopAfterCurrent)
            .checked(m.stop_after_current),
        e.item("&Cursor follows playback", Cmd::CursorFollowsPlayback)
            .checked(m.cursor_follows_playback),
        Item::sep(),
        Item::sub("Spee&d", Menu::new(speed_items)),
        e.item("&Equalizer\u{2026}", Cmd::Equalizer),
        Item::sep(),
        Item::sub("Output de&vice", Menu::new(dev_items)),
        e.item("E&xclusive mode", Cmd::Exclusive)
            .checked(e.exclusive),
        Item::sep(),
        Item::sub(
            "S&eek",
            Menu::new(vec![
                e.item("&Back 5 s", Cmd::SeekBack).enabled(seek_ok),
                e.item("&Forward 5 s", Cmd::SeekForward).enabled(seek_ok),
            ]),
        ),
    ])
}

pub fn order_menu(cur: Order, e: &MenuEnv) -> Menu {
    Menu::new(
        Order::ALL
            .iter()
            .map(|o| {
                let label = match o {
                    Order::Default => "&Default",
                    Order::RepeatPlaylist => "Repeat &playlist",
                    Order::RepeatTrack => "Repeat &track",
                    Order::Shuffle => "&Shuffle",
                };
                e.item(label, Cmd::SetOrder(*o)).checked(*o == cur)
            })
            .collect(),
    )
}

fn rg_menu(e: &MenuEnv, enabled: bool) -> Menu {
    Menu::new(vec![
        e.item("Scan as &tracks", Cmd::RgScanTracks)
            .enabled(enabled),
        e.item("Scan as &albums", Cmd::RgScanAlbums)
            .enabled(enabled),
        e.item("&Remove ReplayGain info", Cmd::RgRemove)
            .enabled(enabled),
    ])
}

fn tagging_menu(e: &MenuEnv, enabled: bool) -> Menu {
    Menu::new(vec![
        e.item("&Auto track number", Cmd::AutoTrackNumber)
            .enabled(enabled),
        e.item("&Format from file name\u{2026}", Cmd::FormatFromFileName)
            .enabled(enabled),
    ])
}

/// Library › Lyrics and the row menu's Lyrics submenu: they act on the track
/// of the lyrics panel (`enabled`: the menu's own condition, such as the row
/// menu's right-clicked track being that track).
fn lyrics_menu(e: &MenuEnv, enabled: bool) -> Menu {
    let (track, text) = lyrics_state(e);
    Menu::new(vec![
        e.item("&Search lyrics\u{2026}", Cmd::LyricsSearch)
            .enabled(enabled && track),
        e.item("Save as .&lrc", Cmd::LyricsSaveLrc)
            .enabled(enabled && text),
        e.item("&Embed in tags", Cmd::LyricsEmbed)
            .enabled(enabled && text && lyrics_file(e)),
        e.item("&Edit lyrics\u{2026}", Cmd::LyricsEdit)
            .enabled(enabled && track),
    ])
}

/// The panel's track has its own audio file (lyrics can be embedded).
fn lyrics_file(e: &MenuEnv) -> bool {
    e.m.track(e.u.lyrics.track)
        .is_some_and(|t| t.subsong == 0 && !t.is_stream() && !t.path.is_empty())
}

/// Lyrics panel context menu (§13.4).
pub fn lyrics_context(e: &MenuEnv) -> Menu {
    use crate::ui::lyrics::FontSize;
    let l = &e.u.lyrics;
    let (track, text) = lyrics_state(e);
    let synced = l.synced();
    let fonts = [
        ("&Small", FontSize::Small),
        ("&Medium", FontSize::Medium),
        ("&Large", FontSize::Large),
    ];
    let font = Menu::new(
        fonts
            .iter()
            .enumerate()
            .map(|(i, (label, f))| Item::cmd(label, Cmd::LyricsFont(i as u8)).checked(l.font == *f))
            .collect(),
    );
    let align = Menu::new(vec![
        Item::cmd("&Left", Cmd::LyricsAlign(0)).checked(!l.center),
        Item::cmd("&Center", Cmd::LyricsAlign(1)).checked(l.center),
    ]);
    Menu::new(vec![
        Item::cmd("Offset &+0.5 s", Cmd::LyricsOffsetUp).enabled(synced),
        Item::cmd("Offset &\u{2212}0.5 s", Cmd::LyricsOffsetDown).enabled(synced),
        Item::cmd("&Reset offset", Cmd::LyricsOffsetReset).enabled(synced && l.offset_ms != 0),
        Item::sep(),
        e.item("&Search lyrics\u{2026}", Cmd::LyricsSearch)
            .enabled(track),
        e.item("&Edit lyrics\u{2026}", Cmd::LyricsEdit)
            .enabled(track),
        e.item("Save as .&lrc", Cmd::LyricsSaveLrc).enabled(text),
        e.item("Em&bed in tags", Cmd::LyricsEmbed)
            .enabled(text && lyrics_file(e)),
        Item::cmd("&Copy", Cmd::LyricsCopy).enabled(text),
        Item::sep(),
        Item::sub("&Font size", font),
        Item::sub("&Alignment", align),
        Item::cmd("Rel&oad", Cmd::LyricsReload).enabled(track),
    ])
}

fn library(e: &MenuEnv) -> Menu {
    let sel = has_selection(e.m);
    let playing = e.m.now.is_some() && e.m.status != PlayStatus::Stopped;
    Menu::new(vec![
        e.item("&Search\u{2026}", Cmd::LibrarySearch),
        e.item("&Radio browser\u{2026}", Cmd::RadioBrowser),
        Item::sep(),
        e.item("Res&can library", Cmd::Rescan),
        e.item("Configure &folders\u{2026}", Cmd::ConfigureFolders),
        Item::sep(),
        Item::sub("Replay&Gain", rg_menu(e, sel)),
        Item::sub("&Tagging", tagging_menu(e, sel)),
        Item::sub("&Lyrics", lyrics_menu(e, sel || playing)),
    ])
}

fn help(e: &MenuEnv) -> Menu {
    Menu::new(vec![
        e.item("Check for &updates\u{2026}", Cmd::CheckUpdates),
        e.item("&About Lorem", Cmd::About),
    ])
}

/// Row context menu (§6.4).
pub fn row_context(e: &MenuEnv) -> Menu {
    let sel = has_selection(e.m);
    let ed = editable(e.m);
    let mut send = vec![e.item("&New playlist", Cmd::SendToNew)];
    for (i, p) in e.m.playlists.iter().enumerate() {
        if i == e.m.active || p.is_read_only() {
            continue;
        }
        send.push(Item::cmd(&p.name.replace('&', "&&"), Cmd::SendTo(i as u16)));
    }
    let mut rating: Vec<Item> = (1..=5u8)
        .map(|r| {
            let stars = format!(
                "{}{}",
                "\u{2605}".repeat(r as usize),
                "\u{2606}".repeat(5 - r as usize)
            );
            e.item(&stars, Cmd::Rate(r))
        })
        .collect();
    rating.push(Item::sep());
    rating.push(e.item("&Clear", Cmd::Rate(0)));
    Menu::new(vec![
        e.item("&Play", Cmd::PlayFocused).bold().enabled(sel),
        e.item("Add to &queue", Cmd::AddToQueue).enabled(sel),
        e.item("&Remove", Cmd::Remove).enabled(sel && ed),
        Item::sep(),
        e.item("Show in &Explorer", Cmd::ShowInExplorer)
            .enabled(sel),
        Item::sub("&Send to", Menu::new(send)).enabled(sel),
        Item::sub("R&ating", Menu::new(rating)).enabled(sel),
        Item::sub("Replay&Gain", rg_menu(e, sel)).enabled(sel),
        Item::sub("&Tagging", tagging_menu(e, sel)).enabled(sel),
        Item::sub("&Lyrics", lyrics_menu(e, sel && focus_is_lyrics(e))).enabled(sel),
        Item::sep(),
        e.item("Pr&operties", Cmd::Properties).enabled(sel),
    ])
}

/// Tab context menu (§15 "Sekmeler").
pub fn tab_context(e: &MenuEnv, on_tab: bool) -> Menu {
    Menu::new(vec![
        e.item("&New playlist", Cmd::NewPlaylist),
        e.item("New &autoplaylist\u{2026}", Cmd::NewAutoplaylist),
        Item::sep(),
        e.item("&Rename", Cmd::RenamePlaylist).enabled(on_tab),
        e.item("&Duplicate", Cmd::DuplicatePlaylist).enabled(on_tab),
        e.item("&Save as\u{2026}", Cmd::SavePlaylistAs)
            .enabled(on_tab),
        Item::sep(),
        e.item("Re&move", Cmd::ClosePlaylist).enabled(on_tab),
    ])
}

/// Column header context menu (§15 "Sütunlar").
pub fn header_context(visible: &[Col]) -> Menu {
    let mut items: Vec<Item> = Col::OPTIONAL
        .iter()
        .enumerate()
        .map(|(i, c)| Item::cmd(c.label(), Cmd::ToggleColumn(i as u8)).checked(visible.contains(c)))
        .collect();
    items.push(Item::sep());
    items.push(Item::cmd("&Reset columns", Cmd::ResetColumns));
    Menu::new(items)
}

/// Library tree context menu (§7.5); `library`: the node holds library tracks.
pub fn tree_context(library: bool) -> Menu {
    Menu::new(vec![
        Item::cmd("&Send to current playlist", Cmd::TreeSendCurrent).enabled(library),
        Item::cmd("&Add to current playlist", Cmd::TreeAddCurrent).enabled(library),
        Item::cmd("Send to &new playlist", Cmd::TreeSendNew).enabled(library),
        Item::cmd("&Play", Cmd::TreePlay).enabled(library),
    ])
}

/// Search box context menu: the tree view (§7.5).
pub fn tree_view_menu(current: crate::library::tree::View) -> Menu {
    Menu::new(
        crate::library::tree::View::ALL
            .iter()
            .enumerate()
            .map(|(i, v)| {
                Item::cmd(&v.label().replace('&', "&&"), Cmd::TreeView(i as u8))
                    .checked(*v == current)
            })
            .collect(),
    )
}

/// Album art context menu (§7.4).
pub fn art_context(has_art: bool, has_selection: bool) -> Menu {
    Menu::new(vec![
        Item::cmd("&Save cover as\u{2026}", Cmd::SaveCover).enabled(has_art),
        Item::cmd("&Copy", Cmd::CopyCover).enabled(has_art),
        Item::cmd("&Embed into selected files", Cmd::EmbedCover).enabled(has_art && has_selection),
    ])
}

/// Notification area menu (§16 "Tepsi"), shown as a native menu by `app::tray`.
/// Enabled states follow the Playback menu.
pub fn tray(m: &Model) -> Menu {
    let playing = m.status == PlayStatus::Playing;
    let stopped = m.status == PlayStatus::Stopped;
    let empty = m.active_playlist().map(|p| p.is_empty()).unwrap_or(true);
    let idle_empty = stopped && empty;
    Menu::new(vec![
        Item::cmd(if playing { "&Pause" } else { "&Play" }, Cmd::PlayPause).enabled(!idle_empty),
        Item::cmd("&Next", Cmd::Next).enabled(!idle_empty),
        Item::cmd("Pre&vious", Cmd::Previous).enabled(!idle_empty),
        Item::cmd("&Stop", Cmd::Stop).enabled(!stopped),
        Item::sep(),
        Item::cmd("Show &Lorem", Cmd::ShowWindow).bold(),
        Item::cmd("E&xit", Cmd::Exit),
    ])
}

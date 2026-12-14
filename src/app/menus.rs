//! Menu contents (§6.1 menu bar, §6.4 row context menu, combos, tabs, header, art).
//! The labels are the `[menu.*]` texts of the interface language (§18), read
//! each time a menu is built.

use super::commands::{Cmd, CommandPlace, KeyMap};
use super::model::{Model, Order, PlayStatus};
use crate::i18n::Lang;
use crate::playlist::columns::CustomColumns;
use crate::plugins::{CommandConfig, CommandMode, ShowIn};
use crate::ui::menu::{Item, Menu};
use crate::ui::menu_icons as mi;
use crate::ui::state::{LayoutKind, UiState};
use crate::ui::theme::ThemeMode;
use crate::ui::vis::{Options as VisOptions, VisCmd, VisKind};
use crate::ui::widgets::listview::Col;

/// What the menus need to know besides the model.
pub struct MenuEnv<'a> {
    pub m: &'a Model,
    pub u: &'a UiState,
    pub keys: &'a KeyMap,
    pub always_on_top: bool,
    pub exclusive: bool,
    /// Headphone crossfeed on (Playback › Headphone crossfeed, Faz 26).
    pub crossfeed: bool,
    /// Output device names (index = `Cmd::OutputDevice`), `None` selected = follow default.
    pub devices: &'a [String],
    pub device: Option<usize>,
    /// Installed ASIO drivers (index = `Cmd::OutputAsio`) and the chosen one (Faz 34).
    pub asio: &'a [String],
    pub asio_device: Option<usize>,
    pub can_undo: bool,
    pub can_redo: bool,
    pub lyrics_visible: bool,
    /// Time left on the sleep timer's countdown (Faz 24).
    pub sleep_left_ms: Option<u64>,
    /// The quick tag presets' menu labels (Faz 45), in order.
    pub quick_tags: &'a [String],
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

/// The language of the menu texts: the interface language (in tests, the one
/// [`in_lang`] picked for the thread).
fn lang() -> Lang {
    #[cfg(test)]
    if let Some(l) = TEST_LANG.with(std::cell::Cell::get) {
        return l;
    }
    crate::i18n::lang()
}

/// The text of `key` (a `[menu.*]` label) in the menus' language.
pub(crate) fn tx(key: &'static str) -> &'static str {
    crate::i18n::text_in(lang(), key)
}

/// A menu label without its access key marks (`Recently &added` → `Recently
/// added`; `&&` stays one `&`).
pub fn plain_label(label: &str) -> String {
    label
        .replace("&&", "\u{1}")
        .replace('&', "")
        .replace('\u{1}', "&")
}

#[cfg(test)]
thread_local! {
    static TEST_LANG: std::cell::Cell<Option<Lang>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with the menus of this thread built in `lang` (tests check both
/// languages without changing the process-wide one).
#[cfg(test)]
pub fn in_lang<T>(lang: Lang, f: impl FnOnce() -> T) -> T {
    let old = TEST_LANG.with(|l| l.replace(Some(lang)));
    let out = f();
    TEST_LANG.with(|l| l.set(old));
    out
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
        e.item(tx("menu.file.open"), Cmd::Open),
        e.item(tx("menu.file.add_files"), Cmd::AddFiles),
        e.item(tx("menu.file.add_folder"), Cmd::AddFolder),
        e.item(tx("menu.file.add_location"), Cmd::AddLocation),
        Item::sep(),
        e.item(tx("menu.new_playlist"), Cmd::NewPlaylist),
        e.item(tx("menu.file.load_playlist"), Cmd::LoadPlaylist),
        e.item(tx("menu.file.save_playlist"), Cmd::SavePlaylist),
        Item::sep(),
        e.item(tx("menu.file.preferences"), Cmd::Preferences),
        Item::sep(),
        e.item(tx("menu.file.exit"), Cmd::Exit),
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
        e.item(tx("menu.edit.sort_artist"), Cmd::SortArtist),
        e.item(tx("menu.edit.sort_album"), Cmd::SortAlbum),
        e.item(tx("menu.edit.sort_title"), Cmd::SortTitle),
        e.item(tx("menu.edit.sort_track_number"), Cmd::SortTrackNumber),
        e.item(tx("menu.edit.sort_path"), Cmd::SortPath),
        e.item(tx("menu.edit.sort_randomize"), Cmd::SortRandomize),
        e.item(tx("menu.edit.sort_reverse"), Cmd::SortReverse),
    ]);
    Menu::new(vec![
        e.item(tx("menu.edit.undo"), Cmd::Undo).enabled(e.can_undo),
        e.item(tx("menu.edit.redo"), Cmd::Redo).enabled(e.can_redo),
        Item::sep(),
        e.item(tx("menu.edit.cut"), Cmd::Cut).enabled(sel && ed),
        e.item(tx("menu.copy"), Cmd::Copy).enabled(sel),
        e.item(tx("menu.edit.paste"), Cmd::Paste).enabled(ed),
        Item::sep(),
        e.item(tx("menu.edit.select_all"), Cmd::SelectAll)
            .enabled(nonempty),
        e.item(tx("menu.edit.invert_selection"), Cmd::InvertSelection)
            .enabled(nonempty),
        Item::sep(),
        e.item(tx("menu.edit.remove"), Cmd::Remove)
            .enabled(sel && ed),
        e.item(tx("menu.edit.crop"), Cmd::Crop).enabled(sel && ed),
        e.item(tx("menu.edit.remove_dead"), Cmd::RemoveDead)
            .enabled(nonempty && ed),
        e.item(tx("menu.edit.remove_duplicates"), Cmd::RemoveDuplicates)
            .enabled(nonempty && ed),
        Item::sep(),
        Item::sub(tx("menu.edit.sort"), sort)
            .icon(mi::SORT)
            .enabled(nonempty && ed),
        Item::sub(tx("menu.edit.quick_tags"), quick_tags_menu(e, sel, true)).icon(mi::TAG),
    ])
}

/// The quick tag presets (Faz 45) as a submenu: Edit › Quick tags (`edit`:
/// with Edit quick tags… after them, and a disabled line while there are
/// none) and the row menu's Quick tag. Names are shown as typed.
fn quick_tags_menu(e: &MenuEnv, sel: bool, edit: bool) -> Menu {
    let mut items: Vec<Item> = e
        .quick_tags
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let cmd = Cmd::QuickTag(i as u8);
            Item::cmd(&name.replace('&', "&&"), cmd)
                .key(e.keys.label_for(cmd))
                .enabled(sel)
        })
        .collect();
    if edit {
        if items.is_empty() {
            // A line only: no preset (and no bindable command) behind it.
            let none = Cmd::QuickTag(u8::MAX);
            items.push(Item::cmd(tx("menu.edit.quick_tags_none"), none).enabled(false));
        }
        items.push(Item::sep());
        items.push(e.item(tx("menu.edit.quick_tags_edit"), Cmd::EditQuickTags));
    }
    Menu::new(items)
}

fn view(e: &MenuEnv) -> Menu {
    let layout = Menu::new(vec![
        e.item(tx("menu.view.layout_classic"), Cmd::LayoutClassic)
            .checked(e.u.layout == LayoutKind::Classic),
        e.item(tx("menu.view.layout_advanced"), Cmd::LayoutAdvanced)
            .checked(e.u.layout == LayoutKind::Advanced),
        e.item(tx("menu.view.layout_custom"), Cmd::LayoutCustom)
            .checked(e.u.layout == LayoutKind::Custom),
        Item::sep(),
        e.item(tx("menu.view.customize_layout"), Cmd::CustomizeLayout),
    ]);
    let theme = Menu::new(vec![
        e.item(tx("menu.view.theme_system"), Cmd::ThemeSystem)
            .checked(e.u.theme_mode == ThemeMode::System),
        e.item(tx("menu.view.theme_light"), Cmd::ThemeLight)
            .checked(e.u.theme_mode == ThemeMode::Light),
        e.item(tx("menu.view.theme_dark"), Cmd::ThemeDark)
            .checked(e.u.theme_mode == ThemeMode::Dark),
    ]);
    Menu::new(vec![
        Item::sub(tx("menu.view.layout"), layout).icon(mi::LAYOUT),
        Item::sub(tx("menu.view.theme"), theme).icon(mi::CONTRAST),
        Item::sep(),
        e.item(tx("menu.view.lyrics"), Cmd::Lyrics)
            .checked(e.lyrics_visible),
        e.item(tx("menu.view.mini_player"), Cmd::MiniPlayer)
            .checked(e.u.mini_player),
        e.item(tx("menu.view.toolbar"), Cmd::ToolbarVisible)
            .checked(e.u.toolbar_visible),
        e.item(tx("menu.view.status_bar"), Cmd::StatusBar)
            .checked(e.u.status_visible),
        e.item(tx("menu.view.waveform_seekbar"), Cmd::WaveformSeekbar)
            .checked(e.u.waveform_seekbar),
        e.item(tx("menu.view.album_grid"), Cmd::AlbumGrid)
            .checked(e.u.grid.center),
        // Faz 40: docked in layouts A and B; the custom layout places its
        // panel with Customize… (checked while it shows there).
        e.item(tx("menu.view.playlist_manager"), Cmd::PlaylistManager)
            .checked(e.u.plman_shown())
            .enabled(e.u.layout != LayoutKind::Custom),
        e.item(tx("menu.view.always_on_top"), Cmd::AlwaysOnTop)
            .checked(e.always_on_top),
        Item::sep(),
        e.item(tx("menu.view.customize_toolbar"), Cmd::CustomizeToolbar),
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
    speed_items.push(
        e.item(tx("menu.playback.speed_custom"), Cmd::SpeedCustom)
            .checked(custom),
    );
    let asio = e.asio_device.is_some();
    let mut dev_items = vec![e
        .item(tx("menu.playback.output_default"), Cmd::OutputDefault)
        .checked(e.device.is_none() && !asio)];
    for (i, name) in e.devices.iter().enumerate() {
        let label = name.replace('&', "&&");
        dev_items.push(
            e.item(&label, Cmd::OutputDevice(i as u16))
                .checked(e.device == Some(i) && !asio),
        );
    }
    // ASIO drivers: a group of their own (Faz 34).
    if !e.asio.is_empty() {
        dev_items.push(Item::sep());
    }
    for (i, name) in e.asio.iter().enumerate() {
        let label = crate::i18n::format(tx("asio.device"), &[("name", name)]).replace('&', "&&");
        dev_items.push(
            e.item(&label, Cmd::OutputAsio(i as u16))
                .checked(e.asio_device == Some(i)),
        );
    }
    let seek_ok = !stopped
        && m.now
            .as_ref()
            .map(|n| !n.info.is_stream() && n.duration_ms > 0)
            .unwrap_or(false);
    Menu::new(vec![
        e.item(tx("menu.play"), Cmd::Play).enabled(!idle_empty),
        e.item(tx("menu.playback.pause"), Cmd::Pause)
            .enabled(!stopped),
        e.item(tx("menu.stop"), Cmd::Stop).enabled(!stopped),
        e.item(tx("menu.previous"), Cmd::Previous)
            .enabled(!idle_empty),
        e.item(tx("menu.next"), Cmd::Next).enabled(!idle_empty),
        e.item(tx("menu.playback.random"), Cmd::Random)
            .enabled(!idle_empty),
        Item::sep(),
        Item::sub(tx("menu.playback.order"), order).icon(mi::REPEAT),
        e.item(tx("menu.playback.artist_radio"), Cmd::ArtistRadio)
            .enabled(m.now.as_ref().is_some_and(|n| !n.info.is_stream()) || has_selection(m)),
        Item::sep(),
        Item::sub(tx("menu.playback.stop_after"), stop_after_menu(e)).icon(mi::STOP_AFTER),
        e.item(
            tx("menu.playback.cursor_follows"),
            Cmd::CursorFollowsPlayback,
        )
        .checked(m.cursor_follows_playback),
        Item::sub(tx("menu.playback.sleep"), sleep_menu(e)).icon(mi::TIMER),
        Item::sub(tx("menu.playback.chapters"), chapters_menu(e))
            .icon(mi::BOOKMARK)
            .enabled(!e.m.chapters().is_empty()),
        Item::sep(),
        Item::sub(tx("menu.playback.speed"), Menu::new(speed_items)).icon(mi::GAUGE),
        e.item(tx("menu.playback.equalizer"), Cmd::Equalizer),
        e.item(tx("menu.playback.parametric_eq"), Cmd::ParametricEq),
        e.item(tx("menu.playback.crossfeed"), Cmd::Crossfeed)
            .checked(e.crossfeed),
        e.item(tx("menu.playback.dsp_manager"), Cmd::DspManager),
        Item::sep(),
        Item::sub(tx("menu.playback.output_device"), Menu::new(dev_items)).icon(mi::SPEAKER),
        // An ASIO driver has no exclusive mode of its own to choose.
        e.item(tx("menu.playback.exclusive"), Cmd::Exclusive)
            .checked(e.exclusive && !asio)
            .enabled(!asio),
        Item::sep(),
        Item::sub(
            tx("menu.playback.seek"),
            Menu::new(vec![
                e.item(tx("menu.playback.seek_back"), Cmd::SeekBack)
                    .enabled(seek_ok),
                e.item(tx("menu.playback.seek_forward"), Cmd::SeekForward)
                    .enabled(seek_ok),
                Item::sep(),
                e.item(tx("menu.playback.intro_scan"), Cmd::IntroScan)
                    .checked(m.extras.intro_scan),
            ]),
        )
        .icon(mi::SEEK),
        Item::sub(tx("menu.playback.ab_loop"), ab_menu(e)).icon(mi::AB_LOOP),
        // Faz 39: last, so the items above keep their places.
        Item::sep(),
        cd_item(
            e,
            ("menu.playback.play_cd", "menu.playback.play_cd_menu"),
            Cmd::PlayCd,
        ),
    ])
}

/// Playback › Stop after (Faz 43): the three one-shot modes (one at a time)
/// and the Stop on error setting.
fn stop_after_menu(e: &MenuEnv) -> Menu {
    let m = e.m;
    let x = &m.extras;
    Menu::new(vec![
        e.item(
            tx("menu.playback.stop_after_current"),
            Cmd::StopAfterCurrent,
        )
        .checked(m.stop_after_current),
        e.item(tx("menu.playback.stop_after_album"), Cmd::StopAfterAlbum)
            .checked(x.stop_after_album),
        e.item(tx("menu.playback.stop_after_queue"), Cmd::StopAfterQueue)
            .checked(x.stop_after_queue)
            .enabled(crate::app::playmodes::queue_stop_available(m)),
        Item::sep(),
        e.item(tx("menu.playback.stop_on_error"), Cmd::StopOnError)
            .checked(x.stop_on_error),
    ])
}

/// Playback › A-B loop (Faz 43): unavailable while stopped, for streams and
/// DoP tracks; Set B needs A, Clear a loop or an A.
fn ab_menu(e: &MenuEnv) -> Menu {
    let m = e.m;
    let ok = m.ab_blocked().is_none();
    let ab = m.ab();
    Menu::new(vec![
        e.item(tx("menu.playback.ab_set_a"), Cmd::AbSetA)
            .enabled(ok),
        e.item(tx("menu.playback.ab_set_b"), Cmd::AbSetB)
            .checked(m.ab_span().is_some())
            .enabled(ok && ab.is_some()),
        e.item(tx("menu.playback.ab_clear"), Cmd::AbClear)
            .enabled(ab.is_some()),
    ])
}

/// Playback › Sleep timer (Faz 24): Off, the countdowns (the running one
/// checked, with the time left) and End of current track.
fn sleep_menu(e: &MenuEnv) -> Menu {
    let s = &e.m.sleep;
    let off = s.minutes == 0 && !s.after_track;
    let mut items = vec![e
        .item(tx("menu.playback.sleep_off"), Cmd::Sleep(0))
        .checked(off)];
    items.push(Item::sep());
    for (minutes, key) in crate::app::controller::SLEEP_MINUTES.iter().zip([
        "menu.playback.sleep_15",
        "menu.playback.sleep_30",
        "menu.playback.sleep_45",
        "menu.playback.sleep_60",
        "menu.playback.sleep_90",
    ]) {
        let on = s.minutes == *minutes;
        let label = match e.sleep_left_ms.filter(|_| on) {
            Some(left) => crate::i18n::format(
                tx("menu.playback.sleep_left"),
                &[
                    ("label", &tx(key)),
                    (
                        "time",
                        &crate::util::text::format_duration(left.div_ceil(1000) * 1000),
                    ),
                ],
            ),
            None => tx(key).to_string(),
        };
        items.push(e.item(&label, Cmd::Sleep(*minutes)).checked(on));
    }
    items.push(Item::sep());
    items.push(
        e.item(tx("menu.playback.sleep_after_track"), Cmd::SleepAfterTrack)
            .checked(s.after_track),
    );
    Menu::new(items)
}

/// Most chapters listed in Playback › Chapters: the ones around the playing
/// chapter when a file has more.
const MENU_CHAPTERS: usize = 30;

/// Playback › Chapters (Faz 24): Next / Previous chapter and the chapters
/// (number, title, start time), the playing one checked.
fn chapters_menu(e: &MenuEnv) -> Menu {
    let list = e.m.chapters();
    let cur = e.m.chapter_at();
    let mut items = vec![
        e.item(tx("menu.playback.next_chapter"), Cmd::NextChapter)
            .enabled(cur.is_some_and(|i| i + 1 < list.len())),
        e.item(tx("menu.playback.previous_chapter"), Cmd::PreviousChapter)
            .enabled(cur.is_some()),
    ];
    if !list.is_empty() {
        items.push(Item::sep());
    }
    let first = cur
        .unwrap_or(0)
        .saturating_sub(MENU_CHAPTERS / 2)
        .min(list.len().saturating_sub(MENU_CHAPTERS));
    for (i, c) in list.iter().enumerate().skip(first).take(MENU_CHAPTERS) {
        let title = if c.title.trim().is_empty() {
            crate::i18n::format(tx("menu.playback.chapter_n"), &[("n", &(i + 1))])
        } else {
            format!("{}. {}", i + 1, c.title.trim())
        };
        items.push(
            Item::cmd(
                &title.replace('&', "&&"),
                Cmd::Chapter(i.min(u16::MAX as usize) as u16),
            )
            .key(crate::util::text::format_duration(c.start_ms))
            .checked(cur == Some(i)),
        );
    }
    Menu::new(items)
}

/// The label of a playback order in Playback › Order and the order combo.
fn order_label(o: Order) -> &'static str {
    match o {
        Order::Default => tx("menu.playback.order_default"),
        Order::RepeatPlaylist => tx("menu.playback.order_repeat_playlist"),
        Order::RepeatTrack => tx("menu.playback.order_repeat_track"),
        Order::Shuffle => tx("menu.playback.order_shuffle"),
        Order::SmartShuffle => tx("menu.playback.order_smart_shuffle"),
    }
}

pub fn order_menu(cur: Order, e: &MenuEnv) -> Menu {
    Menu::new(
        Order::ALL
            .iter()
            .map(|o| {
                e.item(order_label(*o), Cmd::SetOrder(*o))
                    .checked(*o == cur)
            })
            .collect(),
    )
}

fn rg_menu(e: &MenuEnv, enabled: bool) -> Menu {
    Menu::new(vec![
        e.item(tx("menu.replaygain.scan_tracks"), Cmd::RgScanTracks)
            .enabled(enabled),
        e.item(tx("menu.replaygain.scan_albums"), Cmd::RgScanAlbums)
            .enabled(enabled),
        e.item(tx("menu.replaygain.remove"), Cmd::RgRemove)
            .enabled(enabled),
    ])
}

fn tagging_menu(e: &MenuEnv, enabled: bool) -> Menu {
    Menu::new(vec![
        e.item(tx("menu.tagging.auto_track_number"), Cmd::AutoTrackNumber)
            .enabled(enabled),
        e.item(
            tx("menu.tagging.format_from_file_name"),
            Cmd::FormatFromFileName,
        )
        .enabled(enabled),
        e.item(tx("menu.tagging.bulk_tag_editor"), Cmd::BulkTagEditor)
            .enabled(enabled),
        e.item(tx("menu.tagging.analyze_bpm_key"), Cmd::AnalyzeBpmKey)
            .enabled(enabled),
        Item::sep(),
        e.item(tx("menu.tagging.import_stats"), Cmd::ImportTagStats)
            .enabled(enabled),
        e.item(tx("menu.tagging.export_stats"), Cmd::ExportTagStats)
            .enabled(enabled),
        // Faz 47: tag values the library keeps for files that cannot take them.
        Item::sep(),
        e.item(tx("menu.tagging.export_external"), Cmd::ExportExternalTags)
            .enabled(enabled && !e.m.store.external().is_empty()),
        e.item(tx("menu.tagging.clear_external"), Cmd::ClearExternalTags)
            .enabled(enabled && !e.m.store.external().is_empty()),
    ])
}

/// Library › Lyrics and the row menu's Lyrics submenu: they act on the track
/// of the lyrics panel (`enabled`: the menu's own condition, such as the row
/// menu's right-clicked track being that track).
fn lyrics_menu(e: &MenuEnv, enabled: bool) -> Menu {
    let (track, text) = lyrics_state(e);
    Menu::new(vec![
        e.item(tx("menu.lyrics.search"), Cmd::LyricsSearch)
            .enabled(enabled && track),
        e.item(tx("menu.lyrics.save_lrc"), Cmd::LyricsSaveLrc)
            .enabled(enabled && text),
        e.item(tx("menu.lyrics.embed"), Cmd::LyricsEmbed)
            .enabled(enabled && text && lyrics_file(e)),
        e.item(tx("menu.lyrics.edit"), Cmd::LyricsEdit)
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
        (tx("menu.lyrics.font_small"), FontSize::Small),
        (tx("menu.lyrics.font_medium"), FontSize::Medium),
        (tx("menu.lyrics.font_large"), FontSize::Large),
    ];
    let font = Menu::new(
        fonts
            .iter()
            .enumerate()
            .map(|(i, (label, f))| Item::cmd(label, Cmd::LyricsFont(i as u8)).checked(l.font == *f))
            .collect(),
    );
    let align = Menu::new(vec![
        Item::cmd(tx("menu.lyrics.align_left"), Cmd::LyricsAlign(0)).checked(!l.center),
        Item::cmd(tx("menu.lyrics.align_center"), Cmd::LyricsAlign(1)).checked(l.center),
    ]);
    Menu::new(vec![
        Item::cmd(tx("menu.lyrics.offset_up"), Cmd::LyricsOffsetUp).enabled(synced),
        Item::cmd(tx("menu.lyrics.offset_down"), Cmd::LyricsOffsetDown).enabled(synced),
        Item::cmd(tx("menu.lyrics.offset_reset"), Cmd::LyricsOffsetReset)
            .enabled(synced && l.offset_ms != 0),
        Item::sep(),
        e.item(tx("menu.lyrics.search"), Cmd::LyricsSearch)
            .enabled(track),
        e.item(tx("menu.lyrics.edit"), Cmd::LyricsEdit)
            .enabled(track),
        e.item(tx("menu.lyrics.save_lrc"), Cmd::LyricsSaveLrc)
            .enabled(text),
        e.item(tx("menu.lyrics.embed"), Cmd::LyricsEmbed)
            .enabled(text && lyrics_file(e)),
        Item::cmd(tx("menu.copy"), Cmd::LyricsCopy).enabled(text),
        Item::sep(),
        Item::sub(tx("menu.lyrics.font_size"), font).icon(mi::TEXT_SIZE),
        Item::sub(tx("menu.lyrics.alignment"), align).icon(mi::ALIGN_LEFT),
        Item::cmd(tx("menu.lyrics.reload"), Cmd::LyricsReload).enabled(track),
    ])
}

fn library(e: &MenuEnv) -> Menu {
    let sel = has_selection(e.m);
    let playing = e.m.now.is_some() && e.m.status != PlayStatus::Stopped;
    Menu::new(vec![
        e.item(tx("menu.library.search"), Cmd::LibrarySearch),
        e.item(tx("menu.library.radio"), Cmd::RadioBrowser),
        Item::sep(),
        e.item(tx("menu.library.rescan"), Cmd::Rescan),
        e.item(tx("menu.library.configure"), Cmd::ConfigureFolders),
        e.item(tx("menu.library.health_center"), Cmd::HealthCenter),
        e.item(tx("menu.library.statistics"), Cmd::ListeningStats),
        e.item(tx("menu.library.organize"), Cmd::OrganizeLibrary),
        Item::sub(tx("menu.library.smart"), smart_menu(e)).icon(mi::WAND),
        Item::sep(),
        Item::sub(tx("menu.replaygain.title"), rg_menu(e, sel)).icon(mi::RG),
        Item::sub(tx("menu.tagging.title"), tagging_menu(e, sel)).icon(mi::TAG),
        Item::sub(tx("menu.lyrics.title"), lyrics_menu(e, sel || playing)).icon(mi::LYRICS),
        // Faz 39: last, so the items above keep their places.
        Item::sep(),
        cd_item(
            e,
            ("menu.library.rip_cd", "menu.library.rip_cd_menu"),
            Cmd::RipCd,
        ),
    ])
}

/// Playback › Play audio CD and Library › Rip audio CD… (Faz 39): one item
/// naming the drive (`keys.0`, with `{drive}`), a submenu of drives when there
/// are several and a disabled item without a drive (both `keys.1`).
fn cd_item(e: &MenuEnv, keys: (&'static str, &'static str), cmd: fn(u8) -> Cmd) -> Item {
    match e.u.cd_drives.as_slice() {
        [] => e.item(tx(keys.1), cmd(0)).enabled(false),
        [one] => {
            let label = crate::i18n::format(tx(keys.0), &[("drive", &format!("{one}:"))]);
            e.item(&label, cmd(0))
        }
        many => Item::sub(
            tx(keys.1),
            Menu::new(
                many.iter()
                    .enumerate()
                    .map(|(i, d)| e.item(&format!("&{d}:"), cmd(i as u8)))
                    .collect(),
            ),
        )
        .icon_opt(crate::ui::menu::cmd_icon(cmd(0))),
    }
}

/// Library › Smart playlists (Faz 24): each item adds its autoplaylist.
fn smart_menu(e: &MenuEnv) -> Menu {
    Menu::new(
        crate::app::controller::SMART_PLAYLISTS
            .iter()
            .enumerate()
            .map(|(i, (key, ..))| e.item(tx(key), Cmd::SmartPlaylist(i as u8)))
            .collect(),
    )
}

fn help(e: &MenuEnv) -> Menu {
    Menu::new(vec![
        e.item(tx("menu.help.check_updates"), Cmd::CheckUpdates),
        e.item(tx("menu.help.about"), Cmd::About),
    ])
}

/// Row context menu (§6.4).
pub fn row_context(e: &MenuEnv) -> Menu {
    let sel = has_selection(e.m);
    let ed = editable(e.m);
    let mut send = vec![e.item(tx("menu.new_playlist"), Cmd::SendToNew)];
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
    rating.push(e.item(tx("menu.context.rating_clear"), Cmd::Rate(0)));
    let mut items = vec![
        e.item(tx("menu.play"), Cmd::PlayFocused)
            .bold()
            .enabled(sel),
        e.item(tx("menu.context.add_to_queue"), Cmd::AddToQueue)
            .enabled(sel),
        e.item(tx("menu.context.artist_radio"), Cmd::ArtistRadioSelection)
            .enabled(sel),
        e.item(tx("menu.context.remove"), Cmd::Remove)
            .enabled(sel && ed),
        Item::sep(),
        e.item(tx("menu.context.show_in_explorer"), Cmd::ShowInExplorer)
            .enabled(sel),
        Item::sub(tx("menu.context.send_to"), Menu::new(send))
            .icon(mi::SEND)
            .enabled(sel),
        Item::sub(tx("menu.context.rating"), Menu::new(rating))
            .icon(mi::STAR)
            .enabled(sel),
        Item::sub(tx("menu.replaygain.title"), rg_menu(e, sel))
            .icon(mi::RG)
            .enabled(sel),
        Item::sub(tx("menu.tagging.title"), tagging_menu(e, sel))
            .icon(mi::TAG)
            .enabled(sel),
    ];
    // Faz 45: only once presets are defined (the default menu stays as it was).
    if !e.quick_tags.is_empty() {
        items.push(
            Item::sub(tx("menu.context.quick_tag"), quick_tags_menu(e, sel, false))
                .icon(mi::TAG)
                .enabled(sel),
        );
    }
    items.extend([
        Item::sub(
            tx("menu.lyrics.title"),
            lyrics_menu(e, sel && focus_is_lyrics(e)),
        )
        .icon(mi::LYRICS)
        .enabled(sel),
        e.item(tx("menu.context.convert"), Cmd::Convert)
            .enabled(sel),
        e.item(tx("menu.context.organize"), Cmd::Organize)
            .enabled(sel),
        Item::sep(),
        e.item(tx("menu.context.properties"), Cmd::Properties)
            .enabled(sel),
    ]);
    Menu::new(items)
}

/// Tab context menu (§15 "Sekmeler").
pub fn tab_context(e: &MenuEnv, on_tab: bool) -> Menu {
    Menu::new(vec![
        e.item(tx("menu.new_playlist"), Cmd::NewPlaylist),
        e.item(tx("menu.context.new_autoplaylist"), Cmd::NewAutoplaylist),
        Item::sep(),
        e.item(tx("menu.context.rename"), Cmd::RenamePlaylist)
            .enabled(on_tab),
        e.item(tx("menu.context.duplicate"), Cmd::DuplicatePlaylist)
            .enabled(on_tab),
        e.item(tx("menu.context.save_as"), Cmd::SavePlaylistAs)
            .enabled(on_tab),
        Item::sep(),
        e.item(tx("menu.context.close_playlist"), Cmd::ClosePlaylist)
            .enabled(on_tab),
    ])
}

/// Column header context menu (§15 "Sütunlar"): the optional columns, the
/// user-defined columns and their commands (Faz 19); `target` is the
/// user-defined column that was right-clicked.
pub fn header_context(visible: &[Col], custom: &CustomColumns, target: Option<u32>) -> Menu {
    let mut items: Vec<Item> = Col::OPTIONAL
        .iter()
        .enumerate()
        .map(|(i, c)| Item::cmd(c.label(), Cmd::ToggleColumn(i as u8)).checked(visible.contains(c)))
        .collect();
    items.push(Item::sep());
    if !custom.is_empty() {
        for c in custom.iter() {
            let id = c.def.id;
            // A name is shown as typed: `&` is not an access key here.
            let label = c.def.name.replace('&', "&&");
            items.push(
                Item::cmd(&label, Cmd::ToggleCustomColumn(id))
                    .checked(visible.contains(&Col::Custom(id))),
            );
        }
        items.push(Item::sep());
    }
    items.push(
        Item::cmd(tx("menu.context.new_custom_column"), Cmd::NewCustomColumn)
            .enabled(!custom.is_full()),
    );
    if let Some(id) = target.filter(|&id| custom.get(id).is_some()) {
        items.push(Item::cmd(
            tx("menu.context.edit_custom_column"),
            Cmd::EditCustomColumn(id),
        ));
        items.push(Item::cmd(
            tx("menu.context.delete_custom_column"),
            Cmd::DeleteCustomColumn(id),
        ));
    }
    items.push(Item::sep());
    items.push(Item::cmd(
        tx("menu.context.reset_columns"),
        Cmd::ResetColumns,
    ));
    Menu::new(items)
}

/// Library tree context menu (§7.5); `library`: the node holds library tracks;
/// `quick`: the quick tag presets' labels (Faz 45), a Quick tag submenu after
/// a separator when there are any.
pub fn tree_context(library: bool, quick: &[String]) -> Menu {
    let mut items = vec![
        Item::cmd(tx("menu.context.tree_send_current"), Cmd::TreeSendCurrent).enabled(library),
        Item::cmd(tx("menu.context.tree_add_current"), Cmd::TreeAddCurrent).enabled(library),
        Item::cmd(tx("menu.context.tree_send_new"), Cmd::TreeSendNew).enabled(library),
        Item::cmd(tx("menu.play"), Cmd::TreePlay).enabled(library),
    ];
    if !quick.is_empty() {
        let presets: Vec<Item> = quick
            .iter()
            .enumerate()
            .map(|(i, name)| {
                Item::cmd(&name.replace('&', "&&"), Cmd::TreeQuickTag(i as u8)).enabled(library)
            })
            .collect();
        items.push(Item::sep());
        items.push(
            Item::sub(tx("menu.context.quick_tag"), Menu::new(presets))
                .icon(mi::TAG)
                .enabled(library),
        );
    }
    Menu::new(items)
}

/// Filter panel row menu (Faz 32b): the library tree's actions for the tracks
/// the lists let through, Play first; `tracks`: the library has some.
pub fn filter_context(tracks: bool) -> Menu {
    Menu::new(vec![
        Item::cmd(tx("menu.play"), Cmd::FilterPlay).enabled(tracks),
        Item::sep(),
        Item::cmd(tx("menu.context.tree_send_current"), Cmd::FilterSendCurrent).enabled(tracks),
        Item::cmd(tx("menu.context.tree_add_current"), Cmd::FilterAddCurrent).enabled(tracks),
        Item::cmd(tx("menu.context.tree_send_new"), Cmd::FilterSendNew).enabled(tracks),
    ])
}

/// Album grid menu (Faz 35): Play, Add to the current playlist, Send to a new
/// one and Show in Explorer for the selected albums (`albums`: there are some),
/// then the order and the tile size.
pub fn grid_context(
    albums: bool,
    sort: crate::library::albums::Sort,
    size: crate::ui::widgets::albumgrid::TileSize,
) -> Menu {
    use crate::library::albums::Sort;
    use crate::ui::widgets::albumgrid::TileSize;
    let sorts = Sort::ALL
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let label = match o {
                Sort::Album => tx("grid.sort_album"),
                Sort::Artist => tx("grid.sort_artist"),
                Sort::Year => tx("grid.sort_year"),
                Sort::Added => tx("grid.sort_added"),
            };
            Item::cmd(label, Cmd::GridSort(i as u8)).checked(*o == sort)
        })
        .collect();
    let sizes = TileSize::ALL
        .iter()
        .enumerate()
        .map(|(i, z)| {
            let label = match z {
                TileSize::Small => tx("grid.size_small"),
                TileSize::Medium => tx("grid.size_medium"),
                TileSize::Large => tx("grid.size_large"),
            };
            Item::cmd(label, Cmd::GridSize(i as u8)).checked(*z == size)
        })
        .collect();
    Menu::new(vec![
        Item::cmd(tx("menu.play"), Cmd::GridPlay)
            .bold()
            .enabled(albums),
        Item::sep(),
        Item::cmd(tx("menu.context.tree_add_current"), Cmd::GridAddCurrent).enabled(albums),
        Item::cmd(tx("menu.context.tree_send_new"), Cmd::GridSendNew).enabled(albums),
        Item::cmd(tx("menu.context.show_in_explorer"), Cmd::GridShowInExplorer).enabled(albums),
        Item::sep(),
        Item::sub(tx("grid.menu_sort"), Menu::new(sorts)).icon(mi::SORT),
        Item::sub(tx("grid.menu_size"), Menu::new(sizes)).icon(mi::TILE_SIZE),
    ])
}

/// The playlist manager's menu (Faz 40), for the active playlist: Play, New
/// playlist, New autoplaylist…, Rename, Duplicate, Edit query… (an
/// autoplaylist's), Delete, Load playlist…, Save as…, Sort by.
pub fn manager_context(e: &MenuEnv, sort: crate::ui::widgets::plman::Sort) -> Menu {
    use crate::ui::widgets::plman::Sort;
    let p = e.m.active_playlist();
    let auto = p.is_some_and(|p| p.is_read_only());
    let empty = p.is_none_or(|p| p.is_empty());
    let sorts = Sort::ALL
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let label = match o {
                Sort::Manual => tx("plman.sort_manual"),
                Sort::Name => tx("plman.sort_name"),
                Sort::Tracks => tx("plman.sort_tracks"),
                Sort::Created => tx("plman.sort_created"),
            };
            Item::cmd(label, Cmd::ManagerSort(i as u8)).checked(*o == sort)
        })
        .collect();
    Menu::new(vec![
        Item::cmd(tx("menu.play"), Cmd::ManagerPlay)
            .bold()
            .enabled(!empty),
        Item::sep(),
        e.item(tx("menu.new_playlist"), Cmd::NewPlaylist),
        e.item(tx("menu.context.new_autoplaylist"), Cmd::NewAutoplaylist),
        Item::sep(),
        e.item(tx("menu.context.rename"), Cmd::RenamePlaylist),
        Item::cmd(tx("plman.menu_duplicate"), Cmd::DuplicatePlaylist),
        Item::cmd(tx("plman.menu_edit_query"), Cmd::EditAutoplaylist).enabled(auto),
        // The manager's own Delete key (not the rows' Remove binding).
        Item::cmd(tx("plman.menu_delete"), Cmd::ClosePlaylist)
            .key("Del")
            .icon(mi::TRASH),
        Item::sep(),
        e.item(tx("plman.menu_load"), Cmd::LoadPlaylist),
        e.item(tx("menu.context.save_as"), Cmd::SavePlaylistAs),
        Item::sep(),
        Item::sub(tx("plman.menu_sort"), Menu::new(sorts)).icon(mi::SORT),
    ])
}

/// Filter panel header menu (Faz 32b): the fields (the list's own checked, the
/// other lists' disabled), then Add list (at most four) and Remove list (one
/// always stays).
pub fn filter_header_context(
    current: crate::library::facets::Field,
    others: &[crate::library::facets::Field],
    lists: usize,
) -> Menu {
    use crate::library::facets::{Field, MAX_LISTS};
    let mut items: Vec<Item> = Field::ALL
        .iter()
        .enumerate()
        .map(|(i, f)| {
            Item::cmd(tx(filter_field_key(*f)), Cmd::FilterField(i as u8))
                .checked(*f == current)
                .enabled(*f == current || !others.contains(f))
        })
        .collect();
    items.push(Item::sep());
    items.push(Item::cmd(tx("filter.add_list"), Cmd::FilterAddList).enabled(lists < MAX_LISTS));
    items.push(Item::cmd(tx("filter.remove_list"), Cmd::FilterRemoveList).enabled(lists > 1));
    Menu::new(items)
}

/// The locale key of a filter field's name.
fn filter_field_key(f: crate::library::facets::Field) -> &'static str {
    use crate::library::facets::Field;
    match f {
        Field::Genre => "filter.field.genre",
        Field::AlbumArtist => "filter.field.album_artist",
        Field::Artist => "filter.field.artist",
        Field::Composer => "filter.field.composer",
        Field::Album => "filter.field.album",
        Field::Year => "filter.field.year",
        Field::Codec => "filter.field.codec",
    }
}

/// Custom commands (Faz 30: `[[plugins.command]]` entries whose `show_in`
/// names `place`) appended to `menu` after a separator, in configuration
/// order; nothing when there are none. Only entries that can run are listed
/// (enabled and valid, `CommandConfig::shows_in`; Preferences › Plugins
/// tells why another is missing). Names are shown as written: `&` is
/// doubled, so they carry no access key and cannot take one of the menu's.
/// `tracks`: the menu has tracks to give; without, only `mode = "none"`
/// entries, which take none, are enabled.
pub fn add_custom_commands(
    menu: &mut Menu,
    commands: &[CommandConfig],
    place: CommandPlace,
    tracks: bool,
) {
    let want = match place {
        CommandPlace::Row => ShowIn::Row,
        CommandPlace::Tree => ShowIn::Tree,
        CommandPlace::Playback => ShowIn::Playback,
    };
    let items: Vec<Item> = commands
        .iter()
        .enumerate()
        .filter(|(_, c)| c.shows_in(&want))
        .filter_map(|(i, c)| {
            let i = u16::try_from(i).ok()?;
            let label = c.name.trim().replace('&', "&&");
            let enabled = tracks || c.mode == CommandMode::None;
            Some(Item::cmd(&label, Cmd::CustomCommand(i, place)).enabled(enabled))
        })
        .collect();
    if !items.is_empty() {
        menu.items.push(Item::sep());
        menu.items.extend(items);
    }
}

/// Search box context menu: the tree view (§7.5), named as the library tree
/// names its views (`View::label`).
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
        Item::cmd(tx("menu.context.save_cover"), Cmd::SaveCover).enabled(has_art),
        Item::cmd(tx("menu.copy"), Cmd::CopyCover).enabled(has_art),
        Item::cmd(tx("menu.context.embed_cover"), Cmd::EmbedCover)
            .enabled(has_art && has_selection),
    ])
}

/// Context menu of a visualization panel (Faz 32): its options, then the
/// Customize Layout window.
pub fn vis_context(kind: VisKind, o: &VisOptions) -> Menu {
    use crate::ui::vis::{BAR_CHOICES, METER_RANGES, RANGE_CHOICES, SCOPE_SPANS};
    let fill = |key: &'static str, n: u8| crate::i18n::format(tx(key), &[("n", &n)]);
    let range = |current: u8, choices: &[u8]| {
        Menu::new(
            choices
                .iter()
                .map(|d| {
                    Item::cmd(&fill("vis.menu_db", *d), Cmd::Vis(VisCmd::Range(kind, *d)))
                        .checked(current == *d)
                })
                .collect(),
        )
    };
    let mut items = match kind {
        VisKind::Spectrum => {
            let bars = BAR_CHOICES
                .iter()
                .map(|n| {
                    let label = match n {
                        0 => tx("vis.menu_bars_auto").to_string(),
                        n => n.to_string(),
                    };
                    Item::cmd(&label, Cmd::Vis(VisCmd::Bars(*n))).checked(o.bars == *n)
                })
                .collect();
            vec![
                Item::sub(tx("vis.menu_bars"), Menu::new(bars)).icon(mi::CHART),
                Item::cmd(tx("vis.menu_peak_hold"), Cmd::Vis(VisCmd::SpectrumPeaks))
                    .checked(o.spectrum_peaks),
                Item::sub(
                    tx("vis.menu_range"),
                    range(o.spectrum_range, &RANGE_CHOICES),
                )
                .icon(mi::RANGE),
            ]
        }
        VisKind::PeakMeter => vec![
            Item::cmd(tx("vis.menu_peak_hold"), Cmd::Vis(VisCmd::MeterPeaks))
                .checked(o.meter_peaks),
            Item::sub(tx("vis.menu_range"), range(o.meter_range, &METER_RANGES)).icon(mi::RANGE),
        ],
        VisKind::Spectrogram => vec![Item::sub(
            tx("vis.menu_range"),
            range(o.spectrogram_range, &RANGE_CHOICES),
        )
        .icon(mi::RANGE)],
        VisKind::Oscilloscope => {
            let spans = SCOPE_SPANS
                .iter()
                .map(|ms| {
                    Item::cmd(&fill("vis.menu_ms", *ms), Cmd::Vis(VisCmd::ScopeSpan(*ms)))
                        .checked(o.scope_ms == *ms)
                })
                .collect();
            vec![
                Item::cmd(tx("vis.menu_mono"), Cmd::Vis(VisCmd::ScopeStereo(false)))
                    .checked(!o.scope_stereo),
                Item::cmd(tx("vis.menu_stereo"), Cmd::Vis(VisCmd::ScopeStereo(true)))
                    .checked(o.scope_stereo),
                Item::sep(),
                Item::sub(tx("vis.menu_span"), Menu::new(spans)).icon(mi::TIMER),
            ]
        }
    };
    items.push(Item::sep());
    items.push(Item::cmd(tx("vis.menu_customize"), Cmd::CustomizeLayout));
    Menu::new(items)
}

/// Notification area menu (§16 "Tepsi"), shown as a native menu by `app::tray`.
/// Enabled states follow the Playback menu.
pub fn tray(m: &Model) -> Menu {
    let playing = m.status == PlayStatus::Playing;
    let stopped = m.status == PlayStatus::Stopped;
    let empty = m.active_playlist().map(|p| p.is_empty()).unwrap_or(true);
    let idle_empty = stopped && empty;
    let play = if playing {
        tx("menu.tray.pause")
    } else {
        tx("menu.play")
    };
    Menu::new(vec![
        Item::cmd(play, Cmd::PlayPause)
            .icon(if playing { mi::PAUSE } else { mi::PLAY })
            .enabled(!idle_empty),
        Item::cmd(tx("menu.next"), Cmd::Next).enabled(!idle_empty),
        Item::cmd(tx("menu.previous"), Cmd::Previous).enabled(!idle_empty),
        Item::cmd(tx("menu.stop"), Cmd::Stop).enabled(!stopped),
        Item::sep(),
        Item::cmd(tx("menu.tray.show"), Cmd::ShowWindow).bold(),
        Item::cmd(tx("menu.tray.exit"), Cmd::Exit),
    ])
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::app::model::PlayStatus;
    use crate::ui::menu::{Action, Check};
    use crate::ui::theme::SystemTheme;

    /// Every `tx("…")` key of this file is in both locale files (`t!` keys are
    /// checked by `i18n`; these are read in the menus' own language).
    #[test]
    fn every_menu_key_exists_in_both_languages() {
        let src: &'static str = include_str!("menus.rs");
        let mut keys = Vec::new();
        for line in src.lines().filter(|l| !l.trim_start().starts_with("//")) {
            let mut rest = line;
            while let Some(i) = rest.find("tx(\"") {
                let after = &rest[i + 4..];
                if let Some(end) = after.find('"') {
                    keys.push(&after[..end]);
                }
                rest = after;
            }
        }
        assert!(keys.len() > 100, "{}", keys.len());
        for k in keys {
            for lang in [Lang::En, Lang::Tr] {
                assert_ne!(crate::i18n::text_in(lang, k), k, "{k} missing in {lang:?}");
            }
        }
    }

    /// Faz 34: the ASIO drivers follow the devices after a separator; the
    /// chosen one is checked and exclusive mode cannot be switched for it.
    #[test]
    fn asio_drivers_are_a_group_of_the_output_menu() {
        use crate::ui::menu::{Action, Check};
        let m = Model::demo(PlayStatus::Stopped);
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let keys = KeyMap::defaults();
        let devices = vec!["Speakers".to_string()];
        let asio = vec!["Generic".to_string(), "USB & Co".to_string()];
        let env = |asio_device| MenuEnv {
            m: &m,
            u: &u,
            keys: &keys,
            always_on_top: false,
            exclusive: true,
            crossfeed: false,
            devices: &devices,
            device: None,
            asio: &asio,
            asio_device,
            can_undo: false,
            can_redo: false,
            lyrics_visible: false,
            sleep_left_ms: None,
            quick_tags: &[],
        };
        let output = |e: &MenuEnv| {
            let bar = in_lang(Lang::En, || menubar(3, e));
            let at = bar
                .items
                .iter()
                .position(|i| plain_label(&i.label) == "Output device")
                .expect("output device");
            let Action::Submenu(sub) = &bar.items[at].action else {
                panic!("submenu");
            };
            (sub.clone(), bar.items[at + 1].clone())
        };
        let (sub, exclusive) = output(&env(None));
        let labels: Vec<String> = sub.items.iter().map(|i| i.label.clone()).collect();
        assert_eq!(
            labels,
            [
                "Follow &default",
                "Speakers",
                "",
                "ASIO: Generic",
                "ASIO: USB && Co"
            ]
        );
        assert!(sub.items[2].is_separator());
        assert_eq!(sub.items[4].action, Action::Cmd(Cmd::OutputAsio(1)));
        assert_eq!(sub.items[0].check, Check::Checked);
        assert!(exclusive.enabled && exclusive.check == Check::Checked);
        let (sub, exclusive) = output(&env(Some(1)));
        let checked: Vec<bool> = sub
            .items
            .iter()
            .map(|i| i.check == Check::Checked)
            .collect();
        assert_eq!(checked, [false, false, false, false, true]);
        assert!(!exclusive.enabled && exclusive.check == Check::None);
    }

    /// Faz 43: Playback › Stop after, A-B loop and Seek › Intro scan follow
    /// the model: the running modes checked, End of queue only with something
    /// queued, the A-B items not while stopped or for DoP, Set B only after
    /// A, Clear only with an A.
    #[test]
    fn playback_extras_follow_the_model() {
        use crate::app::playmodes;
        use crate::ui::menu::{Action, Check};
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let keys = KeyMap::defaults();
        let none: Vec<String> = Vec::new();
        let sub = |m: &Model, label: &str| -> Menu {
            let e = MenuEnv {
                m,
                u: &u,
                keys: &keys,
                always_on_top: false,
                exclusive: false,
                crossfeed: false,
                devices: &none,
                device: None,
                asio: &none,
                asio_device: None,
                can_undo: false,
                can_redo: false,
                lyrics_visible: false,
                sleep_left_ms: None,
                quick_tags: &[],
            };
            let bar = in_lang(Lang::En, || menubar(3, &e));
            let item = bar
                .items
                .iter()
                .find(|i| plain_label(&i.label) == label)
                .expect(label);
            let Action::Submenu(s) = &item.action else {
                panic!("{label}: submenu");
            };
            s.clone()
        };
        let state = |menu: &Menu, cmd: Cmd| {
            let i = menu
                .items
                .iter()
                .find(|i| i.action == Action::Cmd(cmd))
                .expect("item");
            (i.enabled, i.check == Check::Checked)
        };
        let mut m = Model::demo(PlayStatus::Playing);
        m.queue.clear();
        let stop = sub(&m, "Stop after");
        assert_eq!(state(&stop, Cmd::StopAfterCurrent), (true, false));
        assert_eq!(state(&stop, Cmd::StopAfterAlbum), (true, false));
        assert_eq!(
            state(&stop, Cmd::StopAfterQueue),
            (false, false),
            "nothing queued"
        );
        assert_eq!(state(&stop, Cmd::StopOnError), (true, false));
        m.queue = vec![(0, 5)];
        playmodes::toggle_stop(&mut m, playmodes::StopMode::Queue);
        m.extras.stop_on_error = true;
        let stop = sub(&m, "Stop after");
        assert_eq!(state(&stop, Cmd::StopAfterQueue), (true, true));
        assert_eq!(state(&stop, Cmd::StopOnError), (true, true));
        playmodes::toggle_stop(&mut m, playmodes::StopMode::Album);
        let stop = sub(&m, "Stop after");
        assert_eq!(state(&stop, Cmd::StopAfterAlbum), (true, true));
        assert_eq!(state(&stop, Cmd::StopAfterQueue), (true, false));
        let ab = sub(&m, "A-B loop");
        assert_eq!(state(&ab, Cmd::AbSetA), (true, false));
        assert_eq!(state(&ab, Cmd::AbSetB), (false, false), "no A yet");
        assert_eq!(state(&ab, Cmd::AbClear), (false, false));
        playmodes::set_a(&mut m);
        let ab = sub(&m, "A-B loop");
        assert_eq!(state(&ab, Cmd::AbSetB), (true, false));
        assert_eq!(state(&ab, Cmd::AbClear), (true, false));
        if let Some(n) = m.now.as_mut() {
            n.position_ms += 30_000;
        }
        playmodes::set_b(&mut m);
        let ab = sub(&m, "A-B loop");
        assert_eq!(state(&ab, Cmd::AbSetB), (true, true), "looping");
        m.dsd = Some(crate::audio::dop::DsdPath {
            token: 1,
            dsd_rate: 2_822_400,
            channels: 2,
            dop: true,
            rate: 176_400,
            fallback: None,
        });
        let ab = sub(&m, "A-B loop");
        assert_eq!(state(&ab, Cmd::AbSetA), (false, false), "DoP");
        assert!(!state(&ab, Cmd::AbSetB).0);
        m.dsd = None;
        assert_eq!(state(&sub(&m, "Seek"), Cmd::IntroScan), (true, false));
        playmodes::toggle_intro_scan(&mut m);
        assert_eq!(state(&sub(&m, "Seek"), Cmd::IntroScan), (true, true));
        let stopped = Model::demo(PlayStatus::Stopped);
        let ab = sub(&stopped, "A-B loop");
        for cmd in [Cmd::AbSetA, Cmd::AbSetB, Cmd::AbClear] {
            assert_eq!(state(&ab, cmd), (false, false), "{cmd:?} while stopped");
        }
    }

    /// Playback › Play audio CD and Library › Rip audio CD… (Faz 39):
    /// disabled without a drive, naming the only one, a submenu for several.
    #[test]
    fn cd_items_follow_the_drives() {
        let m = Model::demo(PlayStatus::Stopped);
        let keys = KeyMap::defaults();
        let find = |menu: &Menu, cmd: fn(u8) -> Cmd| -> Item {
            menu.items
                .iter()
                .find(|i| match &i.action {
                    Action::Cmd(c) => *c == cmd(0),
                    Action::Submenu(sub) => sub
                        .items
                        .first()
                        .is_some_and(|f| f.action == Action::Cmd(cmd(0))),
                    _ => false,
                })
                .cloned()
                .expect("cd item")
        };
        let menus = |drives: &[char], lang: Lang| {
            let mut u = UiState::new(ThemeMode::Light, SystemTheme::default());
            u.cd_drives = drives.to_vec();
            let e = MenuEnv {
                m: &m,
                u: &u,
                keys: &keys,
                always_on_top: false,
                exclusive: false,
                crossfeed: false,
                devices: &[],
                device: None,
                asio: &[],
                asio_device: None,
                can_undo: false,
                can_redo: false,
                lyrics_visible: false,
                sleep_left_ms: None,
                quick_tags: &[],
            };
            in_lang(lang, || {
                let playback = menubar(3, &e);
                let library = menubar(4, &e);
                for (name, menu) in [("playback", &playback), ("library", &library)] {
                    check_unique(menu, lang, name);
                }
                (find(&playback, Cmd::PlayCd), find(&library, Cmd::RipCd))
            })
        };
        let (play, rip) = menus(&[], Lang::En);
        assert_eq!(play.label, "Pla&y audio CD");
        assert!(!play.enabled && !rip.enabled);
        assert_eq!(rip.label, "R&ip audio CD\u{2026}");
        let (play, rip) = menus(&['D'], Lang::En);
        assert_eq!(play.label, "Pla&y audio CD (D:)");
        assert!(play.enabled && rip.enabled);
        assert_eq!(rip.action, Action::Cmd(Cmd::RipCd(0)));
        let (play, _) = menus(&['D'], Lang::Tr);
        assert_eq!(play.label, "Ses &CD'si \u{00E7}al (D:)");
        let (play, rip) = menus(&['D', 'F'], Lang::En);
        let Action::Submenu(sub) = &play.action else {
            panic!("drive submenu");
        };
        let labels: Vec<&str> = sub.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["&D:", "&F:"]);
        assert_eq!(sub.items[1].action, Action::Cmd(Cmd::PlayCd(1)));
        assert!(matches!(rip.action, Action::Submenu(_)));
        menus(&['D', 'F'], Lang::Tr);
    }

    /// The menus as the tests see them: everything enabled or not, a device
    /// with `&` in its name.
    fn all_menus(lang: Lang) -> Vec<(String, Menu)> {
        let m = Model::demo(PlayStatus::Playing);
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let keys = KeyMap::defaults();
        let devices = vec!["Speakers & Headphones".to_string()];
        let asio = vec!["Driver & Co".to_string()];
        let e = MenuEnv {
            m: &m,
            u: &u,
            keys: &keys,
            always_on_top: false,
            exclusive: false,
            crossfeed: true,
            devices: &devices,
            device: None,
            asio: &asio,
            asio_device: None,
            can_undo: true,
            can_redo: true,
            lyrics_visible: true,
            sleep_left_ms: None,
            quick_tags: &[],
        };
        let quick: Vec<String> = vec!["Mood: Calm & cool".into(), "Rating: 5".into()];
        let with_quick = MenuEnv {
            quick_tags: &quick,
            ..e
        };
        let custom = CustomColumns::new(&[crate::playlist::columns::CustomColumnDef {
            id: 1,
            name: "Year & disc".into(),
            template: "{date:year}".into(),
            align: Default::default(),
        }]);
        in_lang(lang, || {
            let mut out: Vec<(String, Menu)> = (0..6)
                .map(|i| (format!("menubar {i}"), menubar(i, &e)))
                .collect();
            let stopped = Model::new();
            out.extend([
                ("order".to_string(), order_menu(Order::Shuffle, &e)),
                ("row".to_string(), row_context(&e)),
                ("tab".to_string(), tab_context(&e, true)),
                (
                    "header".to_string(),
                    header_context(&Col::OPTIONAL, &custom, Some(1)),
                ),
                ("tree".to_string(), tree_context(true, &[])),
                // Faz 45: the quick tag presets.
                ("row + quick tags".to_string(), row_context(&with_quick)),
                ("tree + quick tags".to_string(), tree_context(true, &quick)),
                ("edit + quick tags".to_string(), menubar(1, &with_quick)),
                (
                    "playlist manager".to_string(),
                    manager_context(&e, crate::ui::widgets::plman::Sort::Name),
                ),
                (
                    "grid".to_string(),
                    grid_context(
                        true,
                        crate::library::albums::Sort::Year,
                        crate::ui::widgets::albumgrid::TileSize::Small,
                    ),
                ),
                (
                    "tree view".to_string(),
                    tree_view_menu(crate::library::tree::View::ArtistAlbum),
                ),
                ("art".to_string(), art_context(true, true)),
                ("lyrics".to_string(), lyrics_context(&e)),
                ("tray playing".to_string(), tray(&m)),
                ("tray stopped".to_string(), tray(&stopped)),
            ]);
            // Faz 32: the visualization panels.
            for k in VisKind::ALL {
                out.push((format!("vis {k:?}"), vis_context(k, &VisOptions::default())));
            }
            // Faz 30: the menus with custom commands at their end.
            let commands = demo_commands();
            for (name, mut menu, place) in [
                ("row + commands", row_context(&e), CommandPlace::Row),
                (
                    "tree + commands",
                    tree_context(true, &[]),
                    CommandPlace::Tree,
                ),
                (
                    "playback + commands",
                    menubar(3, &e),
                    CommandPlace::Playback,
                ),
            ] {
                add_custom_commands(&mut menu, &commands, place, true);
                out.push((name.to_string(), menu));
            }
            out
        })
    }

    /// Custom commands as `config.toml` might list them (Faz 30): names with
    /// `&` and letters the menus use as access keys, one taking no tracks,
    /// one switched off and two invalid ones.
    fn demo_commands() -> Vec<CommandConfig> {
        let c = |name: &str, show_in: Vec<ShowIn>| CommandConfig {
            name: name.into(),
            program: "x.exe".into(),
            show_in,
            ..CommandConfig::default()
        };
        vec![
            c("Open in tag editor", vec![ShowIn::Row, ShowIn::Tree]),
            c("Copy & paste path", vec![ShowIn::Row, ShowIn::Playback]),
            CommandConfig {
                mode: CommandMode::None,
                ..c("Open notes", vec![ShowIn::Playback, ShowIn::Row])
            },
            CommandConfig {
                enabled: false,
                ..c("Switched off", vec![ShowIn::Row])
            },
            c("", vec![ShowIn::Row]),
            c(
                "Toolbar",
                vec![ShowIn::Row, ShowIn::Other("toolbar".into())],
            ),
        ]
    }

    /// The visualization panels' context menus: each panel's options, the
    /// current ones checked, then Customize layout….
    #[test]
    fn visualization_menus_offer_their_options() {
        let cmds = |m: &Menu| -> Vec<(Cmd, bool)> {
            let mut out = Vec::new();
            fn walk(m: &Menu, out: &mut Vec<(Cmd, bool)>) {
                for i in &m.items {
                    match &i.action {
                        Action::Cmd(c) => out.push((*c, i.check == Check::Checked)),
                        Action::Submenu(s) => walk(s, out),
                        Action::Separator => {}
                    }
                }
            }
            walk(m, &mut out);
            out
        };
        let o = VisOptions::default();
        let spectrum = cmds(&vis_context(VisKind::Spectrum, &o));
        let checked: Vec<Cmd> = spectrum.iter().filter(|c| c.1).map(|c| c.0).collect();
        assert_eq!(
            checked,
            vec![
                Cmd::Vis(VisCmd::Bars(0)),
                Cmd::Vis(VisCmd::SpectrumPeaks),
                Cmd::Vis(VisCmd::Range(VisKind::Spectrum, 90)),
            ]
        );
        // Automatic, 16, 32, 64, 128 bars; peak hold; 60, 90, 120 dB; customize.
        assert_eq!(spectrum.len(), 5 + 1 + 3 + 1);
        assert_eq!(spectrum.last().map(|c| c.0), Some(Cmd::CustomizeLayout));
        let meter = cmds(&vis_context(VisKind::PeakMeter, &o));
        assert!(meter.contains(&(Cmd::Vis(VisCmd::Range(VisKind::PeakMeter, 60)), true)));
        assert!(meter.contains(&(Cmd::Vis(VisCmd::Range(VisKind::PeakMeter, 40)), false)));
        let gram = cmds(&vis_context(VisKind::Spectrogram, &o));
        assert_eq!(gram.len(), 3 + 1);
        let o2 = VisOptions {
            scope_stereo: true,
            scope_ms: 40,
            ..o
        };
        let scope = cmds(&vis_context(VisKind::Oscilloscope, &o2));
        assert!(scope.contains(&(Cmd::Vis(VisCmd::ScopeStereo(true)), true)));
        assert!(scope.contains(&(Cmd::Vis(VisCmd::ScopeStereo(false)), false)));
        assert!(scope.contains(&(Cmd::Vis(VisCmd::ScopeSpan(40)), true)));
        // The numbers in the labels: "90 dB", "20 ms".
        let labels = |m: &Menu| -> Vec<String> {
            m.items
                .iter()
                .filter_map(|i| match &i.action {
                    Action::Submenu(s) => {
                        Some(s.items.iter().map(|i| i.label.clone()).collect::<Vec<_>>())
                    }
                    _ => None,
                })
                .flatten()
                .collect()
        };
        assert!(labels(&vis_context(VisKind::Spectrogram, &o)).contains(&"90 dB".to_string()));
        assert!(labels(&vis_context(VisKind::Oscilloscope, &o)).contains(&"20 ms".to_string()));
    }

    #[test]
    fn custom_commands_follow_show_in() {
        let commands = demo_commands();
        let labels =
            |m: &Menu| -> Vec<String> { m.items.iter().map(|i| i.label.clone()).collect() };
        let mut row = Menu::new(vec![Item::cmd("Play", Cmd::PlayFocused)]);
        add_custom_commands(&mut row, &commands, CommandPlace::Row, true);
        assert_eq!(
            labels(&row),
            [
                "Play",
                "",
                "Open in tag editor",
                "Copy && paste path",
                "Open notes"
            ]
        );
        assert_eq!(
            row.items[2].action,
            Action::Cmd(Cmd::CustomCommand(0, CommandPlace::Row))
        );
        assert_eq!(
            row.items[4].action,
            Action::Cmd(Cmd::CustomCommand(2, CommandPlace::Row))
        );
        assert!(row.items.iter().all(|i| i.enabled));
        // Without tracks only the entry that takes none can run.
        let mut row = Menu::new(Vec::new());
        add_custom_commands(&mut row, &commands, CommandPlace::Row, false);
        let enabled: Vec<bool> = row.items.iter().skip(1).map(|i| i.enabled).collect();
        assert_eq!(enabled, [false, false, true]);
        let mut tree = Menu::new(Vec::new());
        add_custom_commands(&mut tree, &commands, CommandPlace::Tree, true);
        assert_eq!(labels(&tree), ["", "Open in tag editor"]);
        assert_eq!(
            tree.items[1].action,
            Action::Cmd(Cmd::CustomCommand(0, CommandPlace::Tree))
        );
        let mut playback = Menu::new(Vec::new());
        add_custom_commands(&mut playback, &commands, CommandPlace::Playback, true);
        assert_eq!(labels(&playback), ["", "Copy && paste path", "Open notes"]);
        // Nothing to add: the menu stays as it was, without a separator.
        let mut plain = Menu::new(vec![Item::cmd("Play", Cmd::PlayFocused)]);
        add_custom_commands(&mut plain, &commands[3..], CommandPlace::Row, true);
        add_custom_commands(&mut plain, &[], CommandPlace::Tree, true);
        assert_eq!(labels(&plain), ["Play"]);
    }

    /// The access key of `label` in lower case (the Turkish rules for
    /// Turkish), if it has one.
    fn access_key(label: &str, lang: Lang) -> Option<String> {
        let mut chars = label.chars();
        while let Some(c) = chars.next() {
            if c == '&' {
                match chars.next() {
                    Some('&') => {}
                    Some(n) => return Some(crate::i18n::to_lower_in(lang, &n.to_string())),
                    None => return None,
                }
            }
        }
        None
    }

    /// Checks one menu level and its submenus; `path` names it in messages.
    pub(crate) fn check_unique(menu: &Menu, lang: Lang, path: &str) {
        let mut seen: Vec<(String, &str)> = Vec::new();
        for item in &menu.items {
            if let Some(k) = access_key(&item.label, lang) {
                assert!(
                    k.chars().all(|c| !c.is_whitespace()),
                    "{lang:?} {path}: {:?} marks a space",
                    item.label
                );
                if let Some((_, other)) = seen.iter().find(|(s, _)| *s == k) {
                    panic!(
                        "{lang:?} {path}: {:?} and {other:?} share the access key {k:?}",
                        item.label
                    );
                }
                seen.push((k, &item.label));
            }
            if let Action::Submenu(sub) = &item.action {
                check_unique(sub, lang, &format!("{path} \u{203A} {}", item.label));
            }
        }
    }

    /// Faz 49: every item of the menu bar's menus, the context menus and the
    /// tray menu has an icon. Menus of values (the column list, the tree's
    /// views, the panels' bars, ranges and spans) keep the check mark.
    #[test]
    fn menu_items_have_icons() {
        for lang in [Lang::En, Lang::Tr] {
            for (name, menu) in all_menus(lang) {
                if name == "header" || name == "tree view" || name.starts_with("vis ") {
                    continue;
                }
                for it in menu.items.iter().filter(|i| !i.is_separator()) {
                    assert!(it.icon.is_some(), "{lang:?} {name}: {:?}", it.label);
                }
            }
        }
    }

    #[test]
    fn access_keys_are_unique_in_every_menu() {
        for lang in [Lang::En, Lang::Tr] {
            // The menu bar itself.
            let titles = crate::ui::widgets::menubar::titles(lang);
            let mut keys: Vec<char> = titles
                .iter()
                .filter_map(|(l, mn)| l.chars().nth(*mn as usize))
                .map(|c| {
                    crate::i18n::to_lower_in(lang, &c.to_string())
                        .chars()
                        .next()
                        .unwrap_or(c)
                })
                .collect();
            keys.sort_unstable();
            keys.dedup();
            assert_eq!(keys.len(), 6, "{lang:?}: {titles:?}");
            for (name, menu) in all_menus(lang) {
                check_unique(&menu, lang, &name);
            }
        }
    }

    /// Both languages have the same items, and an item has an access key in
    /// Turkish exactly when it has one in English.
    fn same_shape(en: &Menu, tr: &Menu, path: &str) {
        assert_eq!(en.items.len(), tr.items.len(), "{path}");
        for (a, b) in en.items.iter().zip(&tr.items) {
            assert_eq!(
                access_key(&a.label, Lang::En).is_some(),
                access_key(&b.label, Lang::Tr).is_some(),
                "{path}: {:?} / {:?}",
                a.label,
                b.label
            );
            assert_eq!(a.check != Check::None, b.check != Check::None, "{path}");
            match (&a.action, &b.action) {
                (Action::Submenu(x), Action::Submenu(y)) => {
                    same_shape(x, y, &format!("{path} \u{203A} {}", a.label))
                }
                (x, y) => assert_eq!(x, y, "{path}: {:?}", a.label),
            }
        }
    }

    #[test]
    fn turkish_menus_match_the_english_ones() {
        let en = all_menus(Lang::En);
        let tr = all_menus(Lang::Tr);
        for ((name, a), (_, b)) in en.iter().zip(&tr) {
            same_shape(a, b, name);
        }
        // A few labels as the user sees them.
        let file = &tr[0].1;
        assert_eq!(file.items[0].label, "&Aç\u{2026}");
        assert_eq!(file.items[0].shortcut, "Ctrl+O");
        let view = &tr[2].1;
        let Action::Submenu(theme) = &view.items[1].action else {
            panic!("View \u{203A} Theme");
        };
        let names: Vec<&str> = theme.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(names, ["&Sistem", "&Açık", "&Koyu"]);
        // English is as it was.
        assert_eq!(en[0].1.items[0].label, "&Open\u{2026}");
        assert_eq!(en[3].1.items[1].label, "P&ause");
    }
}

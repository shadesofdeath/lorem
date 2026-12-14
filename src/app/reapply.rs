//! Settings that change while Lorem runs (README §17.2: Preferences OK /
//! Apply and Reset all settings; §17.1: `config.toml` edited outside Lorem):
//! which value of each key wins ([`merge`]) and what has to be applied again
//! for the new values to take effect ([`reapply`]). Pure functions: the window
//! layer (`gui::prefs_glue`) and [`Controller::reapply_settings`] carry the
//! list out through the paths the menus, the toolbar and the dialogs use.
//!
//! [`Controller::reapply_settings`]: crate::app::controller::Controller::reapply_settings

use crate::config::state::{PrefsState, State};
use crate::config::Settings;
use serde::Deserialize;
use toml::{Table, Value};

/// Something to apply again after the settings changed. [`reapply`] lists
/// them in this order, which is also the order they are carried out in.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Reapply {
    /// `general.language`: kept for the localised interface (README §18).
    Language,
    /// `general.theme` (View › Theme).
    Theme,
    /// `[appearance]` (Faz 42): the colour scheme and the fonts; every window
    /// is themed and laid out again.
    Appearance,
    /// `general.layout` (View › Layout).
    Layout,
    /// Tray behaviour: `general.minimize_to_tray`, `general.close_to_tray`.
    Desktop,
    /// `[shortcuts]`: the key bindings and the global hotkeys.
    Shortcuts,
    /// `general.check_updates` turned on: the start-up check runs if one is due.
    CheckUpdates,
    /// `general.render`: the render targets are made at start-up, so it takes
    /// effect at the next start.
    Render,
    /// `display.group_format`: the playlists regroup.
    GroupFormat,
    /// `display.cursor_follows_playback`.
    CursorFollows,
    /// `display.lyrics_font` / `display.lyrics_align`: the lyrics panel and
    /// the Lyrics window.
    LyricsView,
    /// `display.tree_view`: the library tree.
    TreeView,
    /// `display.vis_refresh_hz`: the visualization panels' timer (Faz 32).
    VisRefresh,
    /// The format strings of `[display]` (Faz 36): window title, status bar,
    /// tray tooltip and mini player.
    Formats,
    /// `display.key_notation`: musical keys are shown in the new notation (Faz 44).
    KeyNotation,
    /// `playback.order`.
    Order,
    /// `playback.volume_db`.
    Volume,
    /// `playback.speed`: the model and the status bar (the engine follows
    /// through [`Reapply::Dsp`]).
    Speed,
    /// ReplayGain and crossfade: `playback.replaygain`, both preamps,
    /// `rg_prevent_clipping`, `crossfade_s`, `crossfade_same_album`.
    Audio,
    /// The engine's DSP settings: `[dsp]`, `playback.speed`, `playback.fade_ms`.
    Dsp,
    /// `playback.stop_on_error`, `playback.intro_scan_s` (Faz 43): the model's
    /// stop on error and intro scan length.
    PlaybackModes,
    /// `playback.keep_display_awake` (Faz 43): the display request follows.
    KeepAwake,
    /// `[dsp]`: open Equalizer, Parametric EQ and DSP Manager windows show the
    /// new values.
    Equalizer,
    /// `[output]`: playback moves to the new output (Playback › Output device).
    Output,
    /// `[lyrics]`: prefetching; LRCLIB and the global folder apply to the
    /// lookups that follow.
    Lyrics,
    /// `art.online`: the covers are looked up again.
    ArtOnline,
    /// `art.cache_mb`: the disk cache keeps to the new size.
    ArtCache,
    /// `[cd]` (Faz 39): the drives' read offsets; the other keys are read
    /// when a disc is played or ripped.
    Cd,
    /// `[lastfm]` / `[listenbrainz]`: the scrobbler and the Integrations page.
    Scrobbler,
    /// `[discord]`: Rich Presence.
    Discord,
    /// `[plugins]` (Faz 30): the hooks and the custom commands take the new
    /// lists; plugin processes restart when their list changed.
    Plugins,
    /// `[tagging]` (Faz 45): the quick tag presets of the menus and shortcuts.
    Tagging,
    /// `[toolbar]` (Faz 41): the toolbar is laid out again with its new items.
    Toolbar,
    /// `[menus]` (Faz 41): the menus leave out the newly hidden items.
    Menus,
}

/// What must be applied again for `new` to be in effect where `old` was.
/// Keys without a live effect: `playback.resume` (read at start-up) and
/// `[library]`, whose folders and watch flags the library database keeps
/// (README §10): a folder newly listed there is added by the window itself
/// (`newly_listed`, watched as `watch` says), and the file then shows the
/// database's list (`listed_folders`).
pub fn reapply(old: &Settings, new: &Settings) -> Vec<Reapply> {
    let (g, h) = (&old.general, &new.general);
    let (d, e) = (&old.display, &new.display);
    let (p, q) = (&old.playback, &new.playback);
    let changes = [
        (g.language != h.language, Reapply::Language),
        (g.theme != h.theme, Reapply::Theme),
        (old.appearance != new.appearance, Reapply::Appearance),
        (g.layout != h.layout, Reapply::Layout),
        (
            g.minimize_to_tray != h.minimize_to_tray || g.close_to_tray != h.close_to_tray,
            Reapply::Desktop,
        ),
        (old.shortcuts != new.shortcuts, Reapply::Shortcuts),
        (!g.check_updates && h.check_updates, Reapply::CheckUpdates),
        (g.render != h.render, Reapply::Render),
        (d.group_format != e.group_format, Reapply::GroupFormat),
        (
            d.cursor_follows_playback != e.cursor_follows_playback,
            Reapply::CursorFollows,
        ),
        (
            d.lyrics_font != e.lyrics_font || d.lyrics_align != e.lyrics_align,
            Reapply::LyricsView,
        ),
        (d.tree_view != e.tree_view, Reapply::TreeView),
        (d.vis_refresh_hz != e.vis_refresh_hz, Reapply::VisRefresh),
        (
            crate::ui::formats::FormatKind::ALL
                .iter()
                .any(|k| k.get(d) != k.get(e)),
            Reapply::Formats,
        ),
        (d.key_notation != e.key_notation, Reapply::KeyNotation),
        (p.order != q.order, Reapply::Order),
        (p.volume_db != q.volume_db, Reapply::Volume),
        (p.speed != q.speed, Reapply::Speed),
        (
            p.replaygain != q.replaygain
                || p.rg_preamp_db != q.rg_preamp_db
                || p.rg_preamp_untagged_db != q.rg_preamp_untagged_db
                || p.rg_prevent_clipping != q.rg_prevent_clipping
                || p.crossfade_s != q.crossfade_s
                || p.crossfade_same_album != q.crossfade_same_album,
            Reapply::Audio,
        ),
        (
            old.dsp != new.dsp || p.speed != q.speed || p.fade_ms != q.fade_ms,
            Reapply::Dsp,
        ),
        (
            p.stop_on_error != q.stop_on_error || p.intro_scan_s != q.intro_scan_s,
            Reapply::PlaybackModes,
        ),
        (
            p.keep_display_awake != q.keep_display_awake,
            Reapply::KeepAwake,
        ),
        (old.dsp != new.dsp, Reapply::Equalizer),
        (old.output != new.output, Reapply::Output),
        (old.lyrics != new.lyrics, Reapply::Lyrics),
        (old.art.online != new.art.online, Reapply::ArtOnline),
        (old.art.cache_mb != new.art.cache_mb, Reapply::ArtCache),
        (old.cd != new.cd, Reapply::Cd),
        (
            old.lastfm != new.lastfm || old.listenbrainz != new.listenbrainz,
            Reapply::Scrobbler,
        ),
        (old.discord != new.discord, Reapply::Discord),
        (old.plugins != new.plugins, Reapply::Plugins),
        (old.tagging != new.tagging, Reapply::Tagging),
        (old.toolbar != new.toolbar, Reapply::Toolbar),
        (old.menus != new.menus, Reapply::Menus),
    ];
    changes
        .into_iter()
        .filter_map(|(changed, r)| changed.then_some(r))
        .collect()
}

/// The settings after an editor (the Preferences window, an edit of
/// `config.toml`) changed `base` into `edited`: every key the editor changed
/// comes from `edited`, every other key from `current` — the settings in
/// effect now — so what changed elsewhere meanwhile (toolbar, menus,
/// Equalizer, Integrations page) is kept. Keys are compared one by one
/// (`section.key`; an array such as `dsp.eq_bands_db` as a whole), the free
/// `[shortcuts]` chords too, including chords the editor removed.
pub fn merge(base: &Settings, edited: &Settings, current: &Settings) -> Settings {
    let (Ok(base), Ok(edited_doc), Ok(mut out)) = (
        Table::try_from(base),
        Table::try_from(edited),
        Table::try_from(current),
    ) else {
        return edited.clone();
    };
    for (name, value) in &edited_doc {
        let before = base.get(name);
        if let (Value::Table(keys), Some(Value::Table(old_keys)), Some(Value::Table(target))) =
            (value, before, out.get_mut(name))
        {
            for (key, v) in keys {
                if old_keys.get(key) != Some(v) {
                    target.insert(key.clone(), v.clone());
                }
            }
            for key in old_keys.keys().filter(|k| !keys.contains_key(*k)) {
                target.remove(key);
            }
        } else if before != Some(value) {
            out.insert(name.clone(), value.clone());
        }
    }
    Settings::deserialize(Value::Table(out)).unwrap_or_else(|_| edited.clone())
}

/// Preferences › Advanced › Reset all settings: every `config.toml` key back
/// to its default, except the library (`[library]`: folders and watching,
/// which belong with the library, like the database), the accounts
/// (`[lastfm]`, `[listenbrainz]`, `[discord]`), which end with their own
/// Disconnect / switch on the Integrations page rather than as a side effect,
/// and `[plugins]`: lists written by hand that Preferences cannot recreate;
/// the quick tag presets (`[[tagging.quick]]`, Faz 45) stay too, the user's
/// own list like the plugin lists.
pub fn reset(current: &Settings) -> Settings {
    Settings {
        tagging: crate::config::settings::TaggingSettings {
            quick: current.tagging.quick.clone(),
            ..Default::default()
        },
        library: current.library.clone(),
        lastfm: current.lastfm.clone(),
        listenbrainz: current.listenbrainz.clone(),
        discord: current.discord.clone(),
        plugins: current.plugins.clone(),
        ..Settings::default()
    }
}

/// `state.toml` after Reset all settings: the Preferences values it keeps
/// (`[prefs]`) go back to their defaults; window, layout, resume point,
/// update check and Last.fm account stay.
pub fn reset_state(st: &State) -> State {
    State {
        prefs: PrefsState::default(),
        ..st.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::dehum::Mains;
    use crate::audio::dsp::peq::{Band, BandKind};
    use crate::config::settings::{
        KeyNotation, Language, Layout, LyricsAlign, LyricsFont, PlaybackOrder, Render,
        ReplayGainMode, Theme, TreeView, VisRefresh,
    };
    use crate::config::state::{LogLevel, ResumeStatus};

    type Change = (&'static str, fn(&mut Settings), &'static [Reapply]);

    /// One change per `config.toml` key and what it must re-apply.
    const CHANGES: &[Change] = &[
        (
            "general.language",
            |s| s.general.language = Language::Tr,
            &[Reapply::Language],
        ),
        (
            "general.layout",
            |s| s.general.layout = Layout::Advanced,
            &[Reapply::Layout],
        ),
        (
            "general.theme",
            |s| s.general.theme = Theme::Dark,
            &[Reapply::Theme],
        ),
        (
            "general.minimize_to_tray",
            |s| s.general.minimize_to_tray = true,
            &[Reapply::Desktop],
        ),
        (
            "general.close_to_tray",
            |s| s.general.close_to_tray = true,
            &[Reapply::Desktop],
        ),
        // Turning it off has nothing to do: no check is started.
        (
            "general.check_updates",
            |s| s.general.check_updates = false,
            &[],
        ),
        (
            "general.render",
            |s| s.general.render = Render::Software,
            &[Reapply::Render],
        ),
        (
            "display.group_format",
            |s| s.display.group_format = "%album%".into(),
            &[Reapply::GroupFormat],
        ),
        (
            "display.cursor_follows_playback",
            |s| s.display.cursor_follows_playback = false,
            &[Reapply::CursorFollows],
        ),
        (
            "display.lyrics_font",
            |s| s.display.lyrics_font = LyricsFont::Large,
            &[Reapply::LyricsView],
        ),
        (
            "display.lyrics_align",
            |s| s.display.lyrics_align = LyricsAlign::Center,
            &[Reapply::LyricsView],
        ),
        (
            "display.tree_view",
            |s| s.display.tree_view = TreeView::Folder,
            &[Reapply::TreeView],
        ),
        (
            "display.vis_refresh_hz",
            |s| s.display.vis_refresh_hz = VisRefresh::Hz60,
            &[Reapply::VisRefresh],
        ),
        // Faz 46: read by the next ReplayGain results window only.
        (
            "playback.rg_true_peak_tags",
            |s| s.playback.rg_true_peak_tags = true,
            &[],
        ),
        (
            "display.key_notation",
            |s| s.display.key_notation = KeyNotation::Camelot,
            &[Reapply::KeyNotation],
        ),
        (
            "display.window_title",
            |s| s.display.window_title = "%title%".into(),
            &[Reapply::Formats],
        ),
        (
            "display.status_bar",
            |s| s.display.status_bar = "%playback_time%".into(),
            &[Reapply::Formats],
        ),
        (
            "display.status_bar_right",
            |s| s.display.status_bar_right = String::new(),
            &[Reapply::Formats],
        ),
        (
            "display.tray_tooltip",
            |s| s.display.tray_tooltip = "%title%".into(),
            &[Reapply::Formats],
        ),
        (
            "display.mini_player_title",
            |s| s.display.mini_player_title = "%artist%".into(),
            &[Reapply::Formats],
        ),
        (
            "display.mini_player_info",
            |s| s.display.mini_player_info = "%album%".into(),
            &[Reapply::Formats],
        ),
        (
            "playback.order",
            |s| s.playback.order = PlaybackOrder::Shuffle,
            &[Reapply::Order],
        ),
        (
            "playback.volume_db",
            |s| s.playback.volume_db = -10.0,
            &[Reapply::Volume],
        ),
        (
            "playback.replaygain",
            |s| s.playback.replaygain = ReplayGainMode::Album,
            &[Reapply::Audio],
        ),
        (
            "playback.rg_preamp_db",
            |s| s.playback.rg_preamp_db = 3.0,
            &[Reapply::Audio],
        ),
        (
            "playback.rg_preamp_untagged_db",
            |s| s.playback.rg_preamp_untagged_db = -6.0,
            &[Reapply::Audio],
        ),
        (
            "playback.rg_prevent_clipping",
            |s| s.playback.rg_prevent_clipping = false,
            &[Reapply::Audio],
        ),
        (
            "playback.crossfade_s",
            |s| s.playback.crossfade_s = 4.0,
            &[Reapply::Audio],
        ),
        (
            "playback.crossfade_same_album",
            |s| s.playback.crossfade_same_album = true,
            &[Reapply::Audio],
        ),
        (
            "playback.fade_ms",
            |s| s.playback.fade_ms = 300,
            &[Reapply::Dsp],
        ),
        (
            "playback.speed",
            |s| s.playback.speed = 1.25,
            &[Reapply::Speed, Reapply::Dsp],
        ),
        ("playback.resume", |s| s.playback.resume = false, &[]),
        (
            "playback.stop_on_error",
            |s| s.playback.stop_on_error = true,
            &[Reapply::PlaybackModes],
        ),
        (
            "playback.intro_scan_s",
            |s| s.playback.intro_scan_s = crate::config::settings::IntroScan::S30,
            &[Reapply::PlaybackModes],
        ),
        (
            "playback.keep_display_awake",
            |s| s.playback.keep_display_awake = true,
            &[Reapply::KeepAwake],
        ),
        (
            "output.device",
            |s| s.output.device = "{0.0.0.00000000}.{x}".into(),
            &[Reapply::Output],
        ),
        (
            "output.exclusive",
            |s| s.output.exclusive = true,
            &[Reapply::Output],
        ),
        (
            "output.dsd_output",
            |s| s.output.dsd_output = crate::config::settings::DsdMode::Dop,
            &[Reapply::Output],
        ),
        (
            "output.buffer_ms",
            |s| s.output.buffer_ms = 250,
            &[Reapply::Output],
        ),
        (
            "output.asio_channel_offset",
            |s| s.output.asio_channel_offset = 2,
            &[Reapply::Output],
        ),
        (
            "output.asio_mono",
            |s| s.output.asio_mono = true,
            &[Reapply::Output],
        ),
        (
            "dsp.eq_enabled",
            |s| s.dsp.eq_enabled = true,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.eq_preset",
            |s| s.dsp.eq_preset = "Rock".into(),
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.eq_bands_db",
            |s| s.dsp.eq_bands_db[9] = 6.0,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.eq_preamp_db",
            |s| s.dsp.eq_preamp_db = -3.0,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.peq_enabled",
            |s| s.dsp.peq_enabled = true,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.peq_preamp_db",
            |s| s.dsp.peq_preamp_db = -6.5,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.peq_bands",
            |s| {
                s.dsp
                    .peq_bands
                    .push(Band::new(BandKind::Peak, 3000.0, -2.0, 2.0))
            },
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.peq_profile",
            |s| s.dsp.peq_profile = "HD 650".into(),
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.crossfeed_enabled",
            |s| s.dsp.crossfeed_enabled = true,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.crossfeed_cutoff_hz",
            |s| s.dsp.crossfeed_cutoff_hz = 650.0,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.crossfeed_feed_db",
            |s| s.dsp.crossfeed_feed_db = 9.5,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.chain",
            |s| s.dsp.chain = vec!["crossfeed".into(), "equalizer".into()],
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.convolver_enabled",
            |s| s.dsp.convolver_enabled = true,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.convolver_file",
            |s| s.dsp.convolver_file = r"D:\IR\room.wav".into(),
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.convolver_normalize",
            |s| s.dsp.convolver_normalize = false,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.convolver_gain_db",
            |s| s.dsp.convolver_gain_db = -3.5,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.convolver_mix",
            |s| s.dsp.convolver_mix = 60,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.convolver_align",
            |s| s.dsp.convolver_align = true,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.declick_enabled",
            |s| s.dsp.declick_enabled = true,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.declick_sensitivity",
            |s| s.dsp.declick_sensitivity = 75,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.declick_crackle",
            |s| s.dsp.declick_crackle = true,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.declick_clicks_only",
            |s| s.dsp.declick_clicks_only = true,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.dehum_enabled",
            |s| s.dsp.dehum_enabled = true,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.dehum_mains",
            |s| s.dsp.dehum_mains = Mains::Hz60,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.dehum_harmonics",
            |s| s.dsp.dehum_harmonics = 3,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.dehum_q",
            |s| s.dsp.dehum_q = 12.0,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.dehum_rumble",
            |s| s.dsp.dehum_rumble = false,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.dehum_rumble_hz",
            |s| s.dsp.dehum_rumble_hz = 30.0,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.chain_presets",
            |s| {
                s.dsp.save_chain_preset("Room");
            },
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.vst3_folders",
            |s| s.dsp.vst3_folders = vec![r"D:\VST3".into()],
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.vst3_system_folder",
            |s| s.dsp.vst3_system_folder = false,
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "dsp.vst3_off",
            |s| s.dsp.vst3_off = vec!["vst3:0123456789ABCDEF0011223344556677".into()],
            &[Reapply::Dsp, Reapply::Equalizer],
        ),
        (
            "library.folders",
            |s| s.library.folders = vec![r"D:\Music".into()],
            &[],
        ),
        ("library.watch", |s| s.library.watch = false, &[]),
        (
            "lyrics.lrclib",
            |s| s.lyrics.lrclib = false,
            &[Reapply::Lyrics],
        ),
        (
            "lyrics.global_folder",
            |s| s.lyrics.global_folder = r"D:\Lyrics".into(),
            &[Reapply::Lyrics],
        ),
        (
            "lyrics.prefetch_next",
            |s| s.lyrics.prefetch_next = false,
            &[Reapply::Lyrics],
        ),
        (
            "art.online",
            |s| s.art.online = false,
            &[Reapply::ArtOnline],
        ),
        (
            "art.cache_mb",
            |s| s.art.cache_mb = 50,
            &[Reapply::ArtCache],
        ),
        ("cd.read_offset", |s| s.cd.read_offset = 6, &[Reapply::Cd]),
        (
            "cd.drive_offsets",
            |s| s.cd.drive_offsets = vec!["E:=+48".into()],
            &[Reapply::Cd],
        ),
        ("cd.secure", |s| s.cd.secure = false, &[Reapply::Cd]),
        ("cd.passes", |s| s.cd.passes = 3, &[Reapply::Cd]),
        ("cd.max_rereads", |s| s.cd.max_rereads = 2, &[Reapply::Cd]),
        ("cd.c2", |s| s.cd.c2 = true, &[Reapply::Cd]),
        ("cd.format", |s| s.cd.format = "wav".into(), &[Reapply::Cd]),
        ("cd.quality", |s| s.cd.quality = 8, &[Reapply::Cd]),
        (
            "cd.naming",
            |s| s.cd.naming = "%title%".into(),
            &[Reapply::Cd],
        ),
        (
            "cd.folder",
            |s| s.cd.folder = r"D:\Rips".into(),
            &[Reapply::Cd],
        ),
        ("cd.write_log", |s| s.cd.write_log = false, &[Reapply::Cd]),
        (
            "cd.accuraterip",
            |s| s.cd.accuraterip = false,
            &[Reapply::Cd],
        ),
        (
            "cd.musicbrainz",
            |s| s.cd.musicbrainz = false,
            &[Reapply::Cd],
        ),
        (
            "lastfm.enabled",
            |s| s.lastfm.enabled = true,
            &[Reapply::Scrobbler],
        ),
        (
            "lastfm.api_key",
            |s| s.lastfm.api_key = "k".into(),
            &[Reapply::Scrobbler],
        ),
        (
            "lastfm.api_secret",
            |s| s.lastfm.api_secret = "s".into(),
            &[Reapply::Scrobbler],
        ),
        (
            "lastfm.session_key",
            |s| s.lastfm.session_key = "x".into(),
            &[Reapply::Scrobbler],
        ),
        (
            "listenbrainz.enabled",
            |s| s.listenbrainz.enabled = true,
            &[Reapply::Scrobbler],
        ),
        (
            "listenbrainz.token",
            |s| s.listenbrainz.token = "t".into(),
            &[Reapply::Scrobbler],
        ),
        (
            "discord.enabled",
            |s| s.discord.enabled = true,
            &[Reapply::Discord],
        ),
        (
            "discord.client_id",
            |s| s.discord.client_id = "1".into(),
            &[Reapply::Discord],
        ),
        (
            "tagging.when_unwritable",
            |s| s.tagging.when_unwritable = crate::config::settings::WhenUnwritable::Library,
            &[Reapply::Tagging],
        ),
    ];

    #[test]
    fn every_key_maps_to_what_it_reapplies() {
        let old = Settings::default();
        for (key, change, want) in CHANGES {
            let mut new = old.clone();
            change(&mut new);
            assert_ne!(new, old, "{key}: the change changes nothing");
            assert_eq!(reapply(&old, &new), *want, "{key}");
            // Back again: the same list (except the update check, which only
            // starts when it is switched on).
            let back = reapply(&new, &old);
            if *key == "general.check_updates" {
                assert_eq!(back, [Reapply::CheckUpdates]);
            } else {
                assert_eq!(back, *want, "{key} back");
            }
        }
        assert!(reapply(&old, &old.clone()).is_empty());
    }

    #[test]
    fn the_key_list_covers_the_whole_schema() {
        // A new `config.toml` key must be added to CHANGES (and to `reapply`).
        let doc = Table::try_from(Settings::default()).expect("table");
        let mut keys: Vec<String> = doc
            .iter()
            .filter(|(name, _)| *name != "shortcuts")
            .flat_map(|(name, section)| {
                let section = section.as_table().cloned().unwrap_or_default();
                section
                    .keys()
                    .map(|k| format!("{name}.{k}"))
                    .collect::<Vec<_>>()
            })
            .collect();
        keys.sort();
        let mut listed: Vec<String> = CHANGES.iter().map(|(k, ..)| k.to_string()).collect();
        listed.sort();
        assert_eq!(listed, keys);
    }

    /// Faz 41: `[toolbar]` and `[menus]` have no keys by default (so they are
    /// not in the schema the list above covers).
    #[test]
    fn toolbar_and_menu_changes() {
        use crate::config::settings::IconSize;
        let old = Settings::default();
        let changes: [Change; 4] = [
            (
                "toolbar.items",
                |s| s.toolbar.items = Some(vec!["play".into()]),
                &[Reapply::Toolbar],
            ),
            (
                "toolbar.icon_size",
                |s| s.toolbar.icon_size = IconSize::Large,
                &[Reapply::Toolbar],
            ),
            (
                "toolbar.labels",
                |s| s.toolbar.labels = true,
                &[Reapply::Toolbar],
            ),
            (
                "menus.hidden",
                |s| s.menus.hidden = vec!["file.exit".into()],
                &[Reapply::Menus],
            ),
        ];
        for (key, change, want) in changes {
            let mut new = old.clone();
            change(&mut new);
            assert_eq!(reapply(&old, &new), want, "{key}");
            assert_eq!(reapply(&new, &old), want, "{key} back");
            // Preferences' edit survives a merge with the settings in effect.
            assert_eq!(merge(&old, &new, &old), new);
            assert_eq!(merge(&new, &old, &new), old);
        }
    }

    /// Faz 42: every `[appearance]` key (absent by default) re-applies the
    /// appearance, and only that.
    #[test]
    fn appearance_changes() {
        let old = Settings::default();
        let changes: [fn(&mut Settings); 8] = [
            |s| s.appearance.font_family = "Calibri".into(),
            |s| s.appearance.font_scale = 120,
            |s| s.appearance.playlist_font_family = "Consolas".into(),
            |s| s.appearance.playlist_font_size = 11,
            |s| s.appearance.lyrics_font_family = "Georgia".into(),
            |s| s.appearance.mono_font_family = "Consolas".into(),
            |s| {
                s.appearance.light.insert("accent".into(), "#123456".into());
            },
            |s| {
                s.appearance.dark.insert("text".into(), "#EEEEEE".into());
            },
        ];
        for change in changes {
            let mut new = old.clone();
            change(&mut new);
            assert_eq!(reapply(&old, &new), [Reapply::Appearance]);
            assert_eq!(reapply(&new, &old), [Reapply::Appearance]);
            // An editor's change back to a default removes the key.
            let m = merge(&new, &old, &new);
            assert_eq!(m.appearance, old.appearance);
            assert_eq!(merge(&old, &new, &old).appearance, new.appearance);
        }
        // Reset all settings takes the scheme and the fonts back too.
        let mut s = old.clone();
        s.appearance.font_scale = 110;
        assert_eq!(reset(&s).appearance, old.appearance);
    }

    #[test]
    fn shortcut_changes() {
        let old = Settings::default();
        let mut new = old.clone();
        new.shortcuts
            .keys
            .insert("Ctrl+O".into(), "file.open".into());
        assert_eq!(reapply(&old, &new), [Reapply::Shortcuts]);
        let mut new = old.clone();
        new.shortcuts
            .global
            .push("Ctrl+Alt+P:playback.playpause".into());
        assert_eq!(reapply(&old, &new), [Reapply::Shortcuts]);
    }

    #[test]
    fn plugin_changes() {
        use crate::plugins::{CommandConfig, HookConfig, ProcessConfig};
        let old = Settings::default();
        let mut new = old.clone();
        new.plugins.command.push(CommandConfig {
            name: "A".into(),
            program: "a.exe".into(),
            ..CommandConfig::default()
        });
        assert_eq!(reapply(&old, &new), [Reapply::Plugins]);
        let mut new = old.clone();
        new.plugins.hook.push(HookConfig::default());
        assert_eq!(reapply(&old, &new), [Reapply::Plugins]);
        let mut new = old.clone();
        new.plugins.process.push(ProcessConfig::default());
        assert_eq!(reapply(&old, &new), [Reapply::Plugins]);
        // An edit of the file replaces a list as a whole and keeps what
        // changed elsewhere meanwhile.
        let mut current = old.clone();
        current.playback.volume_db = -9.0;
        let m = merge(&old, &new, &current);
        assert_eq!(m.plugins, new.plugins);
        assert_eq!(m.playback.volume_db, -9.0);
        // A list the editor emptied is emptied.
        assert_eq!(merge(&new, &old, &new).plugins, old.plugins);
    }

    #[test]
    fn several_changes_come_in_order() {
        let old = Settings::default();
        let mut new = old.clone();
        new.art.online = false;
        new.general.layout = Layout::Advanced;
        new.general.theme = Theme::Light;
        new.playback.speed = 0.75;
        assert_eq!(
            reapply(&old, &new),
            [
                Reapply::Theme,
                Reapply::Layout,
                Reapply::Speed,
                Reapply::Dsp,
                Reapply::ArtOnline
            ]
        );
    }

    #[test]
    fn merge_takes_what_the_editor_changed_and_keeps_the_rest() {
        let base = Settings::default();
        // The editor (Preferences) changed the theme and the crossfade…
        let mut edited = base.clone();
        edited.general.theme = Theme::Dark;
        edited.playback.crossfade_s = 3.0;
        // …while the toolbar changed the volume, the Equalizer a band and the
        // View menu the layout.
        let mut current = base.clone();
        current.playback.volume_db = -12.5;
        current.dsp.eq_bands_db[2] = 4.0;
        current.general.layout = Layout::Advanced;
        let m = merge(&base, &edited, &current);
        assert_eq!(m.general.theme, Theme::Dark);
        assert_eq!(m.playback.crossfade_s, 3.0);
        assert_eq!(m.playback.volume_db, -12.5);
        assert_eq!(m.dsp.eq_bands_db[2], 4.0);
        assert_eq!(m.general.layout, Layout::Advanced);
        // A key changed on both sides: the editor's value wins.
        current.general.theme = Theme::Light;
        assert_eq!(merge(&base, &edited, &current).general.theme, Theme::Dark);
        // Nothing edited: the current settings, unchanged.
        assert_eq!(merge(&base, &base, &current), current);
        // Everything edited from the current settings: the edited ones.
        assert_eq!(merge(&current, &edited, &current), edited);
    }

    #[test]
    fn merge_compares_arrays_and_chords_one_by_one() {
        let mut base = Settings::default();
        base.shortcuts
            .keys
            .insert("Ctrl+O".into(), "file.open".into());
        base.shortcuts
            .keys
            .insert("F5".into(), "playback.play".into());
        // The file lost F5, gained F6 and changed one band…
        let mut edited = base.clone();
        edited.shortcuts.keys.remove("F5");
        edited
            .shortcuts
            .keys
            .insert("F6".into(), "playback.stop".into());
        edited.dsp.eq_bands_db[0] = -2.0;
        // …while the application bound F7 and changed another band.
        let mut current = base.clone();
        current
            .shortcuts
            .keys
            .insert("F7".into(), "playback.next".into());
        current.dsp.eq_bands_db[5] = 5.0;
        let m = merge(&base, &edited, &current);
        let chords: Vec<&str> = m.shortcuts.keys.keys().map(String::as_str).collect();
        assert_eq!(chords, ["Ctrl+O", "F6", "F7"]);
        // The band array is one value: the editor's array wins as a whole.
        assert_eq!(m.dsp.eq_bands_db, edited.dsp.eq_bands_db);
    }

    #[test]
    fn reset_keeps_the_library_the_accounts_and_the_plugins_only() {
        let mut s = Settings::default();
        s.general.theme = Theme::Dark;
        s.general.layout = Layout::Advanced;
        s.playback.volume_db = -20.0;
        s.output.buffer_ms = 400;
        s.library.folders = vec![r"D:\Music".into()];
        s.library.watch = false;
        s.shortcuts.keys.insert("F2".into(), "file.open".into());
        s.lastfm.enabled = true;
        s.lastfm.session_key = "session".into();
        s.listenbrainz.token = "token".into();
        s.discord.client_id = "123".into();
        s.plugins.process.push(crate::plugins::ProcessConfig {
            name: "p".into(),
            program: "p.exe".into(),
            ..Default::default()
        });
        s.tagging.quick = crate::app::quick_tags::demo();
        let r = reset(&s);
        assert_eq!(r.tagging.quick, s.tagging.quick);
        assert_eq!(r.library, s.library);
        assert_eq!(r.lastfm, s.lastfm);
        assert_eq!(r.listenbrainz, s.listenbrainz);
        assert_eq!(r.discord, s.discord);
        assert_eq!(r.plugins, s.plugins);
        let defaults = Settings::default();
        assert_eq!(
            Settings {
                library: defaults.library.clone(),
                lastfm: defaults.lastfm.clone(),
                listenbrainz: defaults.listenbrainz.clone(),
                discord: defaults.discord.clone(),
                plugins: defaults.plugins.clone(),
                tagging: defaults.tagging.clone(),
                ..r
            },
            defaults
        );
    }

    #[test]
    fn reset_state_keeps_everything_but_the_preferences() {
        let mut st = State::default();
        st.window
            .set_rect(crate::geom::Rect::new(10, 20, 1000, 700), 120);
        st.view.status_bar = false;
        st.resume.path = r"C:\Music\a.flac".into();
        st.resume.status = ResumeStatus::Paused;
        st.lastfm.user = "someone".into();
        st.update.tag = "v0.2.0".into();
        st.prefs = PrefsState {
            log_level: LogLevel::Debug,
            keep_stop_after_current: true,
            stop_after_current: true,
        };
        let r = reset_state(&st);
        assert_eq!(r.prefs, PrefsState::default());
        assert_eq!(
            State {
                prefs: st.prefs,
                ..r
            },
            st
        );
    }
}

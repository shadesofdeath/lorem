//! Preferences ↔ application (§17.2): the values the window starts from, what
//! OK / Apply keeps and puts into effect at once, the buttons that act at
//! once, and `config.toml` reloaded when it is edited outside Lorem (§17.1).

use super::{DialogResult, Gui, APP_DIALOG};
use crate::app::config_watch::ConfigWatch;
use crate::app::dialogs::{PrefsCmd, PrefsValues};
use crate::app::filetypes;
use crate::app::radio::Done;
use crate::app::reapply::{self, Reapply};
use crate::audio::output::OutputKind;
use crate::config::settings::LoadResult;
use crate::config::state::PrefsState;
use crate::config::Settings;
use crate::sys::window::{self, Event, WindowId};
use crate::sys::{dialogs, shell};
use crate::util::log::Level;
use crate::{log_error, log_info, t, tn};
use std::cell::RefCell;
use std::path::PathBuf;

/// The window's Preferences and settings-file state.
#[derive(Default)]
pub(super) struct PrefsGlue {
    /// The settings the open Preferences window started from (or last kept
    /// with Apply): OK / Apply takes only what was edited since, so a change
    /// made meanwhile elsewhere (toolbar, menus, Equalizer) is not undone.
    base: RefCell<Option<Settings>>,
    /// `config.toml` as Lorem last wrote or read it: an edit of the file
    /// changes the keys that differ from it.
    file: Option<Settings>,
    /// Watches `config.toml` (not in the demo fixture).
    watch: Option<ConfigWatch>,
}

/// Answers of deferred Preferences actions (dialogs, background work), handed
/// back through `APP_DIALOG`.
pub(super) enum PrefsDone {
    /// Lyrics › Browse…: the chosen folder.
    LyricsFolder(PathBuf),
    /// A status bar message.
    Status(String),
    /// Advanced › Reset all settings, confirmed.
    Reset,
    /// DSP › VST3 › Add folder…: the chosen folder (Faz 38).
    Vst3Folder(PathBuf),
    /// Colors and Fonts › Import…: the scheme read and the file's name (Faz 42).
    Scheme(crate::ui::appearance::Scheme, String),
}

impl Gui {
    /// What the Preferences window shows: the settings in effect (with what
    /// the toolbar and the menus changed since the last save) and the two
    /// values kept in `state.toml`.
    pub(super) fn prefs_values(&self) -> PrefsValues {
        let settings = self.ctl.settings_out(&self.settings);
        *self.prefs_glue.base.borrow_mut() = Some(settings.clone());
        PrefsValues {
            settings,
            log_level: self.state.prefs.log_level.into(),
            keep_stop_after_current: self.ctl.m.keep_stop_after_current,
            quick_sel: Default::default(),
        }
    }

    /// OK / Apply: the edited values go into effect at once and are saved.
    pub(super) fn prefs_save(&mut self, v: PrefsValues) {
        let old = self.ctl.settings_out(&self.settings);
        let base = self
            .prefs_glue
            .base
            .borrow_mut()
            .take()
            .unwrap_or_else(|| old.clone());
        let mut new = reapply::merge(&base, &v.settings, &old);
        // Kept by their own paths: the library database (folders, watch
        // flags) and the Integrations page, which saves at once.
        new.library = old.library.clone();
        new.lastfm = old.lastfm.clone();
        new.listenbrainz = old.listenbrainz.clone();
        new.discord = old.discord.clone();
        // Plugins only shows `[plugins]`: config.toml is where it changes.
        new.plugins = old.plugins.clone();
        // The Keyboard Shortcuts page: its bindings as a whole.
        new.shortcuts = v.settings.shortcuts.clone();
        self.put_settings(&old, new);
        self.settings_dirty = true;
        self.save_settings();
        self.put_prefs_state(v.log_level, v.keep_stop_after_current);
        // The window now shows what it sent.
        *self.prefs_glue.base.borrow_mut() = Some(v.settings);
        self.apply();
    }

    /// Puts `new` into effect where `old` was. Everything that differs is
    /// applied at once (§17.2) through the paths the menus, the toolbar and
    /// the dialogs use; saving is up to the caller.
    fn put_settings(&mut self, old: &Settings, new: Settings) -> Vec<Reapply> {
        // Folders listed by hand in config.toml: the library adds the ones it
        // lacks (none are removed for being left out, README §10).
        let listed = crate::app::library::newly_listed(&old.library, &new.library);
        if let Some(lib) = &self.library {
            lib.add_listed_folders(listed, new.library.watch);
        }
        let what = reapply::reapply(old, &new);
        self.settings = new;
        if what.is_empty() {
            return what;
        }
        log_info!("settings: applying {what:?}");
        self.ctl.reapply_settings(&self.gfx, &self.settings, &what);
        for w in &what {
            match w {
                Reapply::Desktop => self.apply_desktop_settings(),
                // Keyboard Shortcuts (§17.2): key map, global hotkeys and menu
                // chords follow `self.settings.shortcuts`.
                Reapply::Shortcuts => self.apply_shortcuts(),
                Reapply::CheckUpdates => {
                    if let Some(u) = &mut self.updater {
                        u.startup(true, crate::sys::time::unix_now());
                    }
                }
                Reapply::Render => {
                    self.ctl.message(t!("prefs.general.render_restart"));
                }
                Reapply::Dsp => self.push_dsp(),
                // Also the DSP Manager (Faz 33).
                Reapply::Equalizer => {
                    self.sync_dsp_windows(None);
                    self.refresh_vst3_page();
                }
                Reapply::Output => {
                    self.sync_output_env();
                    self.ctl.set_dsd_output(self.settings.output.dsd_output);
                    self.ctl
                        .set_output(OutputKind::configured(&self.settings.output), false);
                }
                Reapply::ArtOnline => {
                    self.thumbs_missing.clear();
                    self.art_want = None;
                    self.refresh_art();
                }
                Reapply::ArtCache => {
                    if let Some(a) = &self.art {
                        a.set_cache_limit(u64::from(self.settings.art.cache_mb) * 1024 * 1024);
                    }
                }
                // The read offsets of the CD drives (Faz 39).
                Reapply::Cd => self.cd_settings_changed(),
                Reapply::Scrobbler => self.integrations_reloaded(),
                Reapply::Discord => {
                    if let Some(p) = &mut self.presence {
                        p.apply(&self.settings.discord);
                    }
                }
                // Every text anew, without a restart (README §18).
                Reapply::Language => self.apply_language(),
                // Faz 42: the colour scheme and fonts, in every window.
                Reapply::Appearance => {
                    if crate::ui::appearance::install(&self.settings.appearance) {
                        self.apply_appearance();
                    }
                }
                // Hooks, plugin processes and the menus' custom commands.
                Reapply::Plugins => self.plugins_reloaded(old),
                // Faz 43: the display request follows the new setting.
                Reapply::KeepAwake => self.sync_display_awake(),
                Reapply::Tagging => {
                    self.ctl.set_quick_tags(&self.settings.tagging.quick);
                    self.ctl
                        .set_when_unwritable(self.settings.tagging.when_unwritable);
                }
                // The controller repaints the lists; the analysis results too.
                Reapply::KeyNotation => {
                    if let Some(w) = &self.analysis_dlg {
                        w.win().invalidate();
                    }
                }
                // The controller took these.
                Reapply::Theme
                | Reapply::Toolbar
                | Reapply::Menus
                | Reapply::Layout
                | Reapply::GroupFormat
                | Reapply::CursorFollows
                | Reapply::LyricsView
                | Reapply::TreeView
                | Reapply::VisRefresh
                | Reapply::Formats
                | Reapply::Order
                | Reapply::Volume
                | Reapply::Speed
                | Reapply::Audio
                | Reapply::PlaybackModes
                | Reapply::Lyrics => {}
            }
        }
        what
    }

    /// Log level and "Stop after current" kept on: in effect at once and
    /// written to `state.toml` at once (the `config.toml` schema has no key
    /// for them).
    fn put_prefs_state(&mut self, level: Level, keep: bool) {
        if crate::config::state::LogLevel::from(level) != self.state.prefs.log_level {
            log_info!("log level: {}", level.name());
        }
        crate::util::log::set_level(level);
        self.ctl.m.keep_stop_after_current = keep;
        let mut st = self.state.clone();
        st.prefs = PrefsState {
            log_level: level.into(),
            keep_stop_after_current: keep,
            stop_after_current: keep && self.ctl.m.stop_after_current,
        };
        if st == self.state {
            return;
        }
        match &self.paths {
            Some(paths) => match st.save(&paths.state_file()) {
                Ok(()) => self.state = st,
                Err(e) => log_error!("saving state: {e}"),
            },
            None => self.state = st,
        }
    }

    /// Preferences buttons that act at once.
    pub(super) fn prefs_command(&mut self, c: PrefsCmd) {
        match c {
            PrefsCmd::RegisterFileTypes | PrefsCmd::UnregisterFileTypes => {
                self.change_file_types(c == PrefsCmd::RegisterFileTypes);
            }
            PrefsCmd::OpenEqualizer => self.open_equalizer(),
            PrefsCmd::PickLyricsFolder => {
                self.prefs_dialog(|owner| {
                    match dialogs::pick_folder(Some(owner), t!("prefs.lyrics.global_folder")) {
                        Ok(Some(dir)) => Some(PrefsDone::LyricsFolder(dir)),
                        Ok(None) => None,
                        Err(e) => Some(PrefsDone::Status(t!(
                            "prefs.lyrics.picker_failed",
                            error = e
                        ))),
                    }
                });
            }
            PrefsCmd::ClearLyricsCache => match &self.lyrics {
                Some(l) => l.clear_cache(self.done_sender(
                    t!("prefs.lyrics.cache_cleared"),
                    t!("prefs.lyrics.clear_failed"),
                )),
                None => self.ctl.message(t!("prefs.lyrics.no_cache")),
            },
            PrefsCmd::ClearArtCache => match &self.art {
                Some(a) => a.clear_cache(
                    self.done_sender(t!("prefs.art.cache_cleared"), t!("prefs.art.clear_failed")),
                ),
                None => self.ctl.message(t!("prefs.art.no_cache")),
            },
            PrefsCmd::ClearRadioRecent => match &self.radio_svc {
                Some(r) => r.clear_recent(self.done_sender(
                    t!("prefs.radio.recent_cleared"),
                    t!("prefs.radio.clear_failed"),
                )),
                None => self.ctl.message(t!("prefs.radio.no_recent")),
            },
            PrefsCmd::ExportRadioFavorites => self.export_radio_favorites(),
            PrefsCmd::OpenDataFolder => self.open_data_folder(),
            // The driver chosen on the page: its own settings dialog (Faz 34).
            // The window edits its quick tag list itself.
            PrefsCmd::QuickAdd
            | PrefsCmd::QuickRemove
            | PrefsCmd::QuickUp
            | PrefsCmd::QuickDown => {}
            PrefsCmd::AsioControlPanel => {
                if let Some(name) = self.prefs.as_ref().and_then(|w| w.asio_driver()) {
                    crate::audio::asio::control_panel(&name);
                }
            }
            PrefsCmd::Backup => self.backup(),
            PrefsCmd::Restore => self.restore(),
            PrefsCmd::ResetAllSettings => {
                self.prefs_dialog(|owner| {
                    dialogs::ask(Some(owner), "Lorem", t!("prefs.advanced.reset_question"))
                        .then_some(PrefsDone::Reset)
                });
            }
            // The window resets the box itself.
            PrefsCmd::ResetFormat(_) => {}
            PrefsCmd::Vst3AddFolder
            | PrefsCmd::Vst3RemoveFolder(_)
            | PrefsCmd::Vst3SystemFolder(_)
            | PrefsCmd::Vst3Scan
            | PrefsCmd::Vst3Unblock(_) => self.vst3_command(c),
            PrefsCmd::PreviewAppearance => self.preview_appearance(),
            PrefsCmd::ImportScheme => self.import_scheme(),
            PrefsCmd::ExportScheme => self.export_scheme(),
        }
        self.apply();
    }

    /// Faz 42: the colour scheme and fonts now in `crate::ui::appearance`
    /// (installed by the caller) in every window: the tokens are built
    /// again, text formats and the native text boxes' fonts are made again
    /// (`sys::fonts::generation`), the lists regroup for the new row heights
    /// and everything is laid out and painted again.
    pub(super) fn apply_appearance(&mut self) {
        self.ctl.close_menu();
        let mode = self.ctl.u.theme_mode;
        self.ctl.u.set_theme(mode);
        self.ctl.u.invalidate_lists();
        self.ctl.m.forget_durations();
        self.search_sync = None;
        self.filter_sync = None;
        self.set_tooltip(None);
        let (w, h) = (self.ctl.f.w, self.ctl.f.h);
        self.relayout(w, h);
        self.sync_filter_search();
        self.apply_titlebar();
        self.refresh_art();
        self.retheme_dialogs();
        self.main.invalidate();
        for p in &self.popups {
            p.win.invalidate();
        }
    }

    /// Colors and Fonts changed: the windows show the edited appearance
    /// until OK / Apply keeps it or the window closes without (Cancel), when
    /// [`Self::restore_appearance`] takes the saved one back.
    fn preview_appearance(&mut self) {
        let Some(a) = self.prefs.as_ref().map(|w| w.appearance()) else {
            return;
        };
        if crate::ui::appearance::install(&a) {
            self.apply_appearance();
        }
    }

    /// The Preferences window closed: the appearance in `config.toml` again
    /// (a no-op after OK, which saved what was previewed).
    pub(super) fn restore_appearance(&mut self) {
        if crate::ui::appearance::install(&self.settings.appearance) {
            self.apply_appearance();
        }
    }

    /// Colors and Fonts › Export…: both themes' overrides as a `.toml` file.
    fn export_scheme(&mut self) {
        use crate::ui::appearance::{scheme_text, ColorSet};
        let Some(a) = self.prefs.as_ref().map(|w| w.appearance()) else {
            return;
        };
        let text = scheme_text(
            &ColorSet::from_table(&a.light),
            &ColorSet::from_table(&a.dark),
        );
        self.prefs_dialog(move |owner| {
            let filters = [(t!("appearance.filter"), "*.toml")];
            let path = match dialogs::save_file(
                Some(owner),
                t!("appearance.export_title"),
                &filters,
                t!("appearance.default_name"),
                "toml",
            ) {
                Ok(Some((path, _))) => path,
                Ok(None) => return None,
                Err(e) => {
                    return Some(PrefsDone::Status(t!("appearance.dialog_failed", error = e)))
                }
            };
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            Some(PrefsDone::Status(
                match std::fs::write(&path, text.as_bytes()) {
                    Ok(()) => t!("appearance.exported", name = name),
                    Err(e) => t!("appearance.export_failed", error = e),
                },
            ))
        });
    }

    /// Colors and Fonts › Import…: a scheme file into the page.
    fn import_scheme(&mut self) {
        self.prefs_dialog(move |owner| {
            let filters = [(t!("appearance.filter"), "*.toml")];
            let path = match dialogs::open_files(
                Some(owner),
                t!("appearance.import_title"),
                &filters,
                false,
            ) {
                Ok(paths) => paths.into_iter().next()?,
                Err(e) => {
                    return Some(PrefsDone::Status(t!("appearance.dialog_failed", error = e)))
                }
            };
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let read = std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|b| {
                    String::from_utf8(b).map_err(|_| t!("config_load.not_utf8").to_string())
                })
                .and_then(|text| crate::ui::appearance::parse_scheme(&text));
            Some(match read {
                Ok(s) => PrefsDone::Scheme(s, name),
                Err(e) => PrefsDone::Status(t!("appearance.import_failed", error = e)),
            })
        });
    }

    /// A deferred Preferences action finished (`APP_DIALOG`).
    pub(super) fn prefs_done(&mut self, r: PrefsDone) {
        match r {
            PrefsDone::LyricsFolder(dir) => {
                if let Some(w) = &mut self.prefs {
                    w.set_lyrics_folder(dir);
                }
            }
            PrefsDone::Status(text) => self.ctl.message(text),
            PrefsDone::Reset => self.reset_all_settings(),
            PrefsDone::Vst3Folder(dir) => self.vst3_folder_added(dir),
            PrefsDone::Scheme(s, name) => {
                let changed = self.prefs.as_mut().is_some_and(|w| w.import_scheme(&s));
                let text = if s.skipped > 0 {
                    tn!("appearance.imported_skipped", s.skipped, name = name)
                } else {
                    t!("appearance.imported", name = name)
                };
                self.ctl.message(text);
                if changed {
                    self.preview_appearance();
                }
                self.apply();
            }
        }
    }

    /// General › Register / Unregister file types (§16), on a short thread:
    /// the registry and the shell notification never hold up the window.
    /// With `LOREM_HOME` set only an in-memory registry changes.
    fn change_file_types(&mut self, register: bool) {
        let status = self.status_sender();
        let spawned = std::thread::Builder::new()
            .name("lorem-filetypes".into())
            .spawn(move || {
                let text = if register {
                    match filetypes::register_file_types() {
                        Ok(()) => t!("prefs.general.types_registered").to_string(),
                        Err(e) => t!("prefs.general.register_failed", error = e),
                    }
                } else {
                    match filetypes::unregister_file_types() {
                        Ok(()) => t!("prefs.general.types_unregistered").to_string(),
                        Err(e) => t!("prefs.general.unregister_failed", error = e),
                    }
                };
                status(text);
            });
        if let Err(e) = spawned {
            self.ctl
                .message(t!("prefs.general.change_failed", error = e));
        }
    }

    /// Radio › Export favorites…: a save dialog, then an M3U8 of the
    /// favourite stations' streams.
    fn export_radio_favorites(&mut self) {
        let favs = &self.ctl.radio_favs;
        let count = favs.iter().filter(|s| !s.stream_url().is_empty()).count();
        let text = crate::app::radio::favorites_m3u8(favs);
        if count == 0 {
            self.ctl.message(t!("prefs.radio.no_favorites"));
            return;
        }
        self.prefs_dialog(move |owner| {
            // The suggested file name is the user's to keep: in their language.
            let filters = [(t!("prefs.radio.filter"), "*.m3u8")];
            let path = match dialogs::save_file(
                Some(owner),
                t!("prefs.radio.export_title"),
                &filters,
                t!("prefs.radio.default_name"),
                "m3u8",
            ) {
                Ok(Some((path, _))) => path,
                Ok(None) => return None,
                Err(e) => {
                    return Some(PrefsDone::Status(t!(
                        "prefs.radio.save_dialog_failed",
                        error = e
                    )))
                }
            };
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            Some(PrefsDone::Status(
                match std::fs::write(&path, text.as_bytes()) {
                    Ok(()) => tn!("prefs.radio.exported", count, name = name),
                    Err(e) => t!("prefs.radio.export_failed", error = e),
                },
            ))
        });
    }

    /// Advanced › Open data folder: Explorer on the folder of `config.toml`.
    fn open_data_folder(&mut self) {
        let Some(dir) = self.paths.as_ref().map(|p| p.data.clone()) else {
            self.ctl.message(t!("prefs.advanced.no_data_folder"));
            return;
        };
        let status = self.status_sender();
        window::defer(Box::new(move || {
            if let Err(e) = shell::open_folder(&dir) {
                log_error!("open data folder: {e}");
                status(t!("prefs.advanced.open_folder_failed", error = e));
            }
            None
        }));
    }

    /// Advanced › Reset all settings, confirmed: every setting back to its
    /// default and in effect at once. The library, the playlists and the
    /// window state stay; so do the accounts ([`reapply::reset`]).
    fn reset_all_settings(&mut self) {
        let old = self.ctl.settings_out(&self.settings);
        let new = reapply::reset(&old);
        self.put_settings(&old, new);
        self.settings_dirty = true;
        self.save_settings();
        let prefs = reapply::reset_state(&self.state).prefs;
        self.put_prefs_state(prefs.log_level.into(), prefs.keep_stop_after_current);
        log_info!("settings reset to their defaults");
        self.ctl.message(t!("prefs.advanced.reset_done"));
        self.refresh_prefs_window();
    }

    /// An open Preferences window shows the settings in effect again.
    fn refresh_prefs_window(&mut self) {
        if self.prefs.is_none() {
            return;
        }
        let values = self.prefs_values();
        if let Some(w) = &mut self.prefs {
            w.set_values(values);
        }
        self.init_prefs_integrations();
        self.refresh_plugin_page();
    }

    /// Runs a modal dialog owned by the Preferences window (the main window
    /// when it is closed) from a deferred task; its answer comes back through
    /// `APP_DIALOG`.
    pub(super) fn prefs_dialog(&self, f: impl FnOnce(WindowId) -> Option<PrefsDone> + 'static) {
        let owner = self.prefs.as_ref().map_or(self.main, |p| p.win());
        let main = self.main;
        let tx = self.dialog_tx.clone();
        window::defer(Box::new(move || {
            let r = f(owner)?;
            tx.send(DialogResult::Prefs(r)).ok()?;
            Some((
                main,
                Event::App {
                    msg: APP_DIALOG,
                    wparam: 0,
                    lparam: 0,
                },
            ))
        }));
    }

    /// Hands a status bar message from another thread (or a deferred task)
    /// to the UI thread.
    fn status_sender(&self) -> impl Fn(String) + Send + 'static {
        let tx = self.dialog_tx.clone();
        let poster = self.main.poster();
        move |text| {
            if tx
                .send(DialogResult::Prefs(PrefsDone::Status(text)))
                .is_ok()
            {
                poster.post(APP_DIALOG, 0, 0);
            }
        }
    }

    /// The outcome of a background clean-up as a status bar message: `done`
    /// with the number of entries removed, or `failed` with the error (texts
    /// in the interface language).
    fn done_sender(&self, done: &'static str, failed: &'static str) -> Done {
        let status = self.status_sender();
        Box::new(move |r| {
            status(match r {
                Ok(n) => tn!("prefs.entries", n, text = done),
                Err(e) => t!("prefs.failed", text = failed, error = e),
            })
        })
    }

    // ----- config.toml edited outside Lorem (§17.1) ----------------------------

    /// Starts following `config.toml` (normal runs; the demo fixture has no
    /// settings file).
    pub(super) fn start_config_watch(&mut self) {
        let Some(paths) = &self.paths else {
            return;
        };
        self.prefs_glue.file = Some(self.settings.clone());
        self.prefs_glue.watch = Some(ConfigWatch::start(
            paths.config_file(),
            Some(self.main.poster()),
        ));
    }

    /// `save_settings` wrote `s` to `config.toml`: not an edit to reload, and
    /// the base the next edit is compared with.
    pub(super) fn config_written(&mut self, s: &Settings) {
        self.prefs_glue.file = Some(s.clone());
        if let Some(w) = &self.prefs_glue.watch {
            match s.to_text() {
                Ok(text) => w.wrote(text.into_bytes()),
                Err(e) => log_error!("config watch: {e}"),
            }
        }
    }

    /// `APP_CONFIG`: `config.toml` changed outside Lorem.
    pub(super) fn config_changed(&mut self) {
        let Some(watch) = &self.prefs_glue.watch else {
            return;
        };
        let writes = watch.writes();
        for r in watch.take() {
            if r.writes != writes {
                // Read before Lorem's latest save, which replaced it.
                continue;
            }
            match r.result {
                Ok(loaded) => self.config_reloaded(loaded),
                Err(reason) => {
                    log_error!("config.toml: {reason}; settings unchanged");
                    self.ctl
                        .message(t!("config_watch.invalid", reason = reason));
                }
            }
        }
    }

    /// The edited file's values go into effect: the keys that differ from the
    /// file as Lorem knew it, the rest stays as it is in the window. Nothing
    /// is written back now (the file is the user's); values that differ from
    /// it — changed here and not saved yet — go with the next save.
    fn config_reloaded(&mut self, loaded: LoadResult) {
        let old = self.ctl.settings_out(&self.settings);
        let before = self
            .prefs_glue
            .file
            .replace(loaded.settings.clone())
            .unwrap_or_else(|| self.settings.clone());
        let new = reapply::merge(&before, &loaded.settings, &old);
        let what = self.put_settings(&old, new);
        self.settings_dirty = self.settings != loaded.settings;
        log_info!("config.toml reloaded: {} change(s)", what.len());
        match loaded.warnings.first() {
            Some(w) => self.ctl.message(format!("config.toml: {w}")),
            None if !what.is_empty() => self.ctl.message(t!("config_watch.reloaded")),
            None => {}
        }
        self.refresh_prefs_window();
    }
}

//! Switching the interface language without a restart (README §18): every
//! text is read again where it is shown.

use super::Gui;
use crate::app::updater::Updater;
use crate::i18n::{self, Lang};
use crate::log_info;

impl Gui {
    /// `general.language` changed (Preferences OK / Apply, `config.toml`, Reset
    /// all settings): the new language is in effect at once. The main window
    /// lays itself out and paints again (menu bar, toolbar, column headers,
    /// status bar; an open menu closes, it would keep the old texts), open
    /// dialogs relabel themselves (`retheme`), and the texts given to Windows
    /// are set again: the window title, the taskbar buttons, the tray tooltip,
    /// the update notice and the jump list. Playlists keep their names, also
    /// the ones the program named (Default, Radio…).
    pub(super) fn apply_language(&mut self) {
        let lang = Lang::resolve(self.settings.general.language);
        if lang == i18n::lang() {
            return;
        }
        i18n::set_lang(lang);
        log_info!("interface language: {}", lang.code());
        self.ctl.close_menu();
        self.sync_popups();
        self.set_tooltip(None);
        let (w, h) = (self.ctl.f.w, self.ctl.f.h);
        self.relayout(w, h);
        let notice = self.updater.as_ref().and_then(Updater::notice);
        self.ctl.set_update_notice(&self.gfx, notice);
        self.retheme_dialogs();
        // Preferences › Output: the bit-perfect line comes from the model; the
        // parametric equalizer and the crossfeed count as the equalizer (Faz 26).
        let bit_perfect = self
            .ctl
            .m
            .bit_perfect_text(self.settings.dsp.shapes_sound());
        if let Some(w) = &mut self.prefs {
            w.set_bit_perfect(bit_perfect);
        }
        self.shell.relabel();
        self.update_title();
        self.sync_tray_tip();
        for p in &self.popups {
            p.win.invalidate();
        }
        // The jump list is written in the language of the moment; a run that
        // saves nothing (the demo fixture) leaves it alone, as at start-up.
        if let Some(paths) = &self.paths {
            crate::app::jumplist::start(false, paths.portable);
        }
    }
}

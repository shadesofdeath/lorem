//! Keyboard shortcuts from the settings (README §6.1, §16, §17.1
//! `[shortcuts]`): the key map the window and its menus use, and the global
//! hotkeys. The rules live in `commands::KeyMap::from_shortcuts` and
//! `app::hotkeys`; this is the glue to [`Gui`].

use super::Gui;
use crate::app::commands::KeyMap;
use crate::app::hotkeys;
use crate::log_warn;

impl Gui {
    /// Builds the key map from the defaults and `[shortcuts]` (entries that
    /// name no key or no command are logged and skipped), registers the global
    /// hotkeys again and hands the ones Windows refused to the status bar and
    /// to an open Preferences window. Menus are built from `ctl.keys` when they
    /// open, so they show the new chords at once. Called at start-up and after
    /// Preferences › OK / Apply stored new settings.
    pub(super) fn apply_shortcuts(&mut self) {
        let (keys, bad) = KeyMap::from_shortcuts(&self.settings.shortcuts);
        for b in &bad {
            log_warn!("{b}");
        }
        self.ctl.keys = keys;
        let failed = self.apply_global_hotkeys();
        if let Some(text) = hotkeys::failure_message(&failed) {
            self.ctl.message(text);
        }
        if let Some(w) = &mut self.prefs {
            w.set_shortcut_failures(failed);
        }
    }

    /// Preferences opened: the global hotkeys Windows refused, for the
    /// Keyboard Shortcuts page's error line.
    pub(super) fn init_prefs_shortcuts(&mut self) {
        let failed = self.global_hotkey_failures();
        if let Some(w) = &mut self.prefs {
            w.set_shortcut_failures(failed);
        }
    }
}

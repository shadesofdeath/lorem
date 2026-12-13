//! Preferences ↔ application (§17.2): the values the window starts from, what
//! OK / Apply keeps, and the buttons that act at once.

use super::Gui;
use crate::app::dialogs::{PrefsCmd, PrefsValues};
use crate::log_info;

impl Gui {
    /// The values the Preferences window starts from.
    pub(super) fn prefs_values(&self) -> PrefsValues {
        PrefsValues {
            settings: self.settings.clone(),
            log_level: crate::util::log::Level::Info,
            keep_stop_after_current: false,
        }
    }

    /// Preferences › OK / Apply.
    pub(super) fn prefs_save(&mut self, v: PrefsValues) {
        if v.settings != self.settings {
            self.settings = v.settings;
            self.save_settings_now();
        }
    }

    /// A Preferences button that acts at once.
    pub(super) fn prefs_command(&mut self, c: PrefsCmd) {
        log_info!("preferences: {c:?} is not available yet");
    }
}

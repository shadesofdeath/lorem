//! Global (system-wide) shortcuts (README §16, §17.1 `[shortcuts] global`): the
//! key map's global bindings registered with `RegisterHotKey`. None by default
//! (§6.1), so nothing is registered unless the user asks for it.

use super::commands::{Chord, Cmd, KeyMap};
use crate::config::settings::Shortcuts;
use crate::sys::hotkey::{
    self, HotkeyError, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
};
use crate::sys::window::WindowId;
use crate::t;

/// Id of the first registration (`WM_HOTKEY` wParam); one per binding after it.
const FIRST_ID: i32 = 1;

/// Why [`GlobalHotkeys::apply`] could not register a binding. Kept as these
/// fixed English texts (with the chord, the failures go to the Preferences
/// window and back); [`failure_message`] shows them in the interface language
/// (§18). Any other reason is the system's own message, shown as it is.
pub const DUPLICATE: &str = "assigned to another command too";
pub const TOO_MANY: &str = "too many global shortcuts";
pub const IN_USE: &str = "already in use by another program";

/// A reason of [`GlobalHotkeys::apply`] in the interface language.
pub fn reason_text(why: &str) -> &str {
    match why {
        DUPLICATE => t!("hotkeys.duplicate"),
        TOO_MANY => t!("hotkeys.too_many"),
        IN_USE => t!("hotkeys.in_use"),
        other => other,
    }
}

/// `RegisterHotKey` arguments of a chord: `MOD_*` flags (with `MOD_NOREPEAT`, so
/// holding the keys does not repeat the command) and the virtual key.
pub fn hotkey_args(c: Chord) -> (u32, u32) {
    let mut mods = MOD_NOREPEAT;
    if c.ctrl {
        mods |= MOD_CONTROL;
    }
    if c.shift {
        mods |= MOD_SHIFT;
    }
    if c.alt {
        mods |= MOD_ALT;
    }
    if c.win {
        mods |= MOD_WIN;
    }
    (mods, u32::from(c.vk))
}

/// `[shortcuts] global` entries (`"Chord:command"`) as bindings. Entries with an
/// unknown key or command are left out and described in the second list.
pub fn bindings_from_settings(s: &Shortcuts) -> (Vec<(Chord, Cmd)>, Vec<String>) {
    let mut out = Vec::new();
    let mut bad = Vec::new();
    for (chord, command) in s.global_bindings() {
        match (Chord::parse(chord), Cmd::from_id(command)) {
            (Some(c), Some(cmd)) => out.push((c, cmd)),
            (None, _) => bad.push(format!(
                "shortcuts.global: \"{chord}\" is not a key combination; ignored"
            )),
            (_, None) => bad.push(format!(
                "shortcuts.global: \"{command}\" is not a command; ignored"
            )),
        }
    }
    (out, bad)
}

/// The system side of [`GlobalHotkeys`] (replaced by a fake in tests).
pub trait Registrar {
    fn register(&mut self, id: i32, mods: u32, vk: u32) -> Result<(), HotkeyError>;
    fn unregister(&mut self, id: i32);
}

/// `RegisterHotKey` / `UnregisterHotKey` for a window (`WM_HOTKEY` goes there).
pub struct WindowRegistrar(pub WindowId);

impl Registrar for WindowRegistrar {
    fn register(&mut self, id: i32, mods: u32, vk: u32) -> Result<(), HotkeyError> {
        hotkey::register(self.0, id, mods, vk)
    }

    fn unregister(&mut self, id: i32) {
        hotkey::unregister(self.0, id);
    }
}

/// The registered global shortcuts. Dropping it unregisters them.
pub struct GlobalHotkeys<R: Registrar> {
    reg: R,
    /// (id, chord, command) of each registered binding.
    active: Vec<(i32, Chord, Cmd)>,
    /// What the last [`GlobalHotkeys::apply`] could not register.
    failed: Vec<(Chord, String)>,
}

impl<R: Registrar> GlobalHotkeys<R> {
    pub fn new(reg: R) -> GlobalHotkeys<R> {
        GlobalHotkeys {
            reg,
            active: Vec::new(),
            failed: Vec::new(),
        }
    }

    /// Unregisters everything, then registers `keys.global`. Returns the bindings
    /// that could not be registered, with the reason (for the status bar and the
    /// shortcut editor's error line, §17.2).
    pub fn apply(&mut self, keys: &KeyMap) -> Vec<(Chord, String)> {
        self.clear();
        let mut failed: Vec<(Chord, String)> = Vec::new();
        for (i, (chord, cmd)) in keys.global.iter().enumerate() {
            let seen = keys.global[..i].iter().any(|(c, _)| c == chord);
            if seen {
                failed.push((*chord, DUPLICATE.to_string()));
                continue;
            }
            let Some(id) = i32::try_from(i)
                .ok()
                .and_then(|i| FIRST_ID.checked_add(i))
                .filter(|&id| id <= hotkey::MAX_ID)
            else {
                failed.push((*chord, TOO_MANY.to_string()));
                continue;
            };
            let (mods, vk) = hotkey_args(*chord);
            match self.reg.register(id, mods, vk) {
                Ok(()) => self.active.push((id, *chord, *cmd)),
                Err(HotkeyError::InUse) => failed.push((*chord, IN_USE.to_string())),
                Err(HotkeyError::Failed(why)) => failed.push((*chord, why)),
            }
        }
        self.failed.clone_from(&failed);
        failed
    }

    /// The bindings the last [`GlobalHotkeys::apply`] could not register, with
    /// the reason (the shortcut editor shows them when it opens).
    pub fn failures(&self) -> &[(Chord, String)] {
        &self.failed
    }

    /// The command of registration `id` (`WM_HOTKEY`).
    pub fn command(&self, id: i32) -> Option<Cmd> {
        self.active
            .iter()
            .find(|(i, _, _)| *i == id)
            .map(|(_, _, c)| *c)
    }

    /// Unregisters everything.
    pub fn clear(&mut self) {
        for (id, _, _) in self.active.drain(..) {
            self.reg.unregister(id);
        }
    }

    /// Number of registered shortcuts.
    pub fn len(&self) -> usize {
        self.active.len()
    }

    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }
}

impl<R: Registrar> Drop for GlobalHotkeys<R> {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Status bar text naming the shortcuts that could not be registered (also
/// the shortcut editor's error line), in the interface language.
pub fn failure_message(failed: &[(Chord, String)]) -> Option<String> {
    match failed {
        [] => None,
        [(c, why)] => Some(t!(
            "hotkeys.not_available",
            chord = c.label(),
            reason = reason_text(why)
        )),
        _ => {
            let names: Vec<String> = failed.iter().map(|(c, _)| c.label()).collect();
            Some(t!("hotkeys.not_available_many", chords = names.join(", ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::rc::Rc;

    /// Records calls; chords in `taken` are owned by "another program".
    #[derive(Default)]
    struct Fake {
        log: Rc<RefCell<Vec<String>>>,
        taken: HashSet<(u32, u32)>,
        live: Rc<RefCell<HashSet<i32>>>,
    }

    impl Registrar for Fake {
        fn register(&mut self, id: i32, mods: u32, vk: u32) -> Result<(), HotkeyError> {
            self.log
                .borrow_mut()
                .push(format!("+{id}:{mods:#x}:{vk:#x}"));
            if self.taken.contains(&(mods, vk)) {
                return Err(HotkeyError::InUse);
            }
            if vk == 0xFF {
                return Err(HotkeyError::Failed("Invalid parameter.".into()));
            }
            self.live.borrow_mut().insert(id);
            Ok(())
        }

        fn unregister(&mut self, id: i32) {
            self.log.borrow_mut().push(format!("-{id}"));
            self.live.borrow_mut().remove(&id);
        }
    }

    fn chord(s: &str) -> Chord {
        Chord::parse(s).unwrap()
    }

    fn keymap(global: &[(&str, Cmd)]) -> KeyMap {
        KeyMap {
            global: global.iter().map(|(k, c)| (chord(k), *c)).collect(),
            ..KeyMap::defaults()
        }
    }

    #[test]
    fn chord_to_register_hotkey_arguments() {
        assert_eq!(hotkey_args(chord("Ctrl+Alt+P")), (0x4003, u32::from(b'P')));
        assert_eq!(hotkey_args(chord("Ctrl+Shift+Right")), (0x4006, 0x27));
        assert_eq!(hotkey_args(chord("Alt+Shift+F12")), (0x4005, 0x7B));
        assert_eq!(hotkey_args(chord("Ctrl+Shift+Alt+Space")), (0x4007, 0x20));
        assert_eq!(hotkey_args(chord("MediaPlayPause")), (0x4000, 0xB3));
        assert_eq!(hotkey_args(chord("Ctrl+0")), (0x4002, 0x30));
        assert_eq!(hotkey_args(chord("Win+Alt+P")), (0x4009, u32::from(b'P')));
    }

    #[test]
    fn nothing_is_registered_by_default() {
        let s = crate::config::Settings::default();
        let (global, bad) = bindings_from_settings(&s.shortcuts);
        assert!(global.is_empty() && bad.is_empty());
        let fake = Fake::default();
        let log = Rc::clone(&fake.log);
        let mut h = GlobalHotkeys::new(fake);
        assert!(h.apply(&KeyMap::defaults()).is_empty());
        assert!(h.is_empty());
        drop(h);
        assert!(log.borrow().is_empty(), "{:?}", log.borrow());
    }

    #[test]
    fn bindings_come_from_the_settings() {
        let s = Shortcuts {
            global: vec![
                "Ctrl+Alt+P:playback.playpause".into(),
                "Ctrl+Alt+Right : playback.next".into(),
                "Ctrl+Bogus:playback.stop".into(),
                "Ctrl+Alt+S:playback.nothing".into(),
                "broken".into(),
            ],
            ..Shortcuts::default()
        };
        let (global, bad) = bindings_from_settings(&s);
        assert_eq!(
            global,
            vec![
                (chord("Ctrl+Alt+P"), Cmd::PlayPause),
                (chord("Ctrl+Alt+Right"), Cmd::Next),
            ]
        );
        assert_eq!(bad.len(), 2, "{bad:?}");
        assert!(bad[0].contains("Ctrl+Bogus"), "{bad:?}");
        assert!(bad[1].contains("playback.nothing"), "{bad:?}");
    }

    #[test]
    fn register_report_and_reapply() {
        let fake = Fake {
            taken: [(0x4003, u32::from(b'N'))].into_iter().collect(),
            ..Fake::default()
        };
        let log = Rc::clone(&fake.log);
        let live = Rc::clone(&fake.live);
        let mut h = GlobalHotkeys::new(fake);
        let keys = keymap(&[
            ("Ctrl+Alt+P", Cmd::PlayPause),
            ("Ctrl+Alt+N", Cmd::Next),
            ("Ctrl+Alt+P", Cmd::Stop),
            ("Ctrl+Alt+B", Cmd::Previous),
        ]);
        let failed = h.apply(&keys);
        assert_eq!(
            failed,
            vec![
                (
                    chord("Ctrl+Alt+N"),
                    "already in use by another program".to_string()
                ),
                (
                    chord("Ctrl+Alt+P"),
                    "assigned to another command too".to_string()
                ),
            ]
        );
        assert_eq!(h.len(), 2);
        assert_eq!(h.command(1), Some(Cmd::PlayPause));
        assert_eq!(h.command(2), None);
        assert_eq!(h.command(4), Some(Cmd::Previous));
        assert_eq!(h.command(99), None);
        assert_eq!(*live.borrow(), [1, 4].into_iter().collect());
        // Re-applying unregisters the old set first.
        log.borrow_mut().clear();
        let failed = h.apply(&keymap(&[("Ctrl+Shift+F9", Cmd::Stop)]));
        assert!(failed.is_empty());
        assert_eq!(*log.borrow(), vec!["-1", "-4", "+1:0x4006:0x78"]);
        assert_eq!(h.command(1), Some(Cmd::Stop));
        // An empty map unregisters everything; so does dropping.
        h.apply(&KeyMap::defaults());
        assert!(live.borrow().is_empty());
        h.apply(&keymap(&[("Ctrl+Alt+P", Cmd::PlayPause)]));
        drop(h);
        assert!(live.borrow().is_empty());
    }

    #[test]
    fn other_failures_keep_the_system_message() {
        let mut h = GlobalHotkeys::new(Fake::default());
        let keys = KeyMap {
            global: vec![(
                Chord {
                    vk: 0xFF,
                    ctrl: true,
                    ..Chord::default()
                },
                Cmd::Stop,
            )],
            ..KeyMap::defaults()
        };
        let failed = h.apply(&keys);
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].1, "Invalid parameter.");
        // Kept for the shortcut editor until the next apply.
        assert_eq!(h.failures(), &failed[..]);
        h.apply(&KeyMap::defaults());
        assert!(h.failures().is_empty());
    }

    #[test]
    fn status_messages_name_the_shortcuts() {
        assert_eq!(failure_message(&[]), None);
        assert_eq!(
            failure_message(&[(
                chord("Ctrl+Alt+P"),
                "already in use by another program".into()
            )])
            .as_deref(),
            Some("Global shortcut Ctrl+Alt+P is not available: already in use by another program")
        );
        assert_eq!(
            failure_message(&[
                (chord("Ctrl+Alt+P"), "x".into()),
                (chord("Ctrl+Shift+F9"), "y".into()),
            ])
            .as_deref(),
            Some("Global shortcuts not available: Ctrl+Alt+P, Ctrl+Shift+F9")
        );
    }

    /// The reasons are kept in English and shown translated (§18); the
    /// system's own message stays as it is.
    #[test]
    fn reasons_have_translations() {
        use crate::i18n::{text_in, Lang};
        for (why, key) in [
            (DUPLICATE, "hotkeys.duplicate"),
            (TOO_MANY, "hotkeys.too_many"),
            (IN_USE, "hotkeys.in_use"),
        ] {
            // Unit tests run in English (no test changes the process language).
            assert_eq!(reason_text(why), why);
            assert_eq!(text_in(Lang::En, key), why);
            let tr = text_in(Lang::Tr, key);
            assert!(tr != why && tr != key, "{key}");
        }
        assert_eq!(reason_text("Invalid parameter."), "Invalid parameter.");
        assert_eq!(
            text_in(Lang::Tr, "hotkeys.in_use"),
            "ba\u{015F}ka bir program taraf\u{0131}ndan kullan\u{0131}l\u{0131}yor"
        );
    }
}

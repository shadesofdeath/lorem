//! Notification area icon logic (README §16): when the icon is shown, what
//! closing and minimizing do, what a click does, the tooltip, and the native form
//! of the icon's menu (`menus::tray`). The Win32 side is `sys::tray`; the window
//! glue is `gui::desktop`.

use super::commands::Cmd;
use super::model::Model;
use crate::config::settings::GeneralSettings;
use crate::sys::tray::{
    MenuEntry, CONTEXT_MENU_EVENT, DOUBLE_CLICK_EVENT, KEY_SELECT_EVENT, SELECT_EVENT, TIP_MAX,
};
use crate::ui::menu::{Action, Menu};

/// `[general] minimize_to_tray` / `close_to_tray` (§17.1, both off by default).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayOptions {
    pub minimize_to_tray: bool,
    pub close_to_tray: bool,
}

impl TrayOptions {
    pub fn from_settings(g: &GeneralSettings) -> TrayOptions {
        TrayOptions {
            minimize_to_tray: g.minimize_to_tray,
            close_to_tray: g.close_to_tray,
        }
    }
}

/// The icon is shown while either option is on, and whenever the window is
/// hidden to the tray (the only way back). With both options off there is no
/// icon, as in Windows' own players.
pub fn icon_wanted(o: TrayOptions, hidden: bool) -> bool {
    o.minimize_to_tray || o.close_to_tray || hidden
}

/// What the title bar close button / Alt+F4 does.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CloseAction {
    Exit,
    HideToTray,
}

/// Close hides to the tray with `close_to_tray`, but only while the icon is
/// really shown (no notification area: Lorem must not vanish while running).
/// File › Exit and the tray menu's Exit never come here.
pub fn close_action(o: TrayOptions, icon_shown: bool) -> CloseAction {
    if o.close_to_tray && icon_shown {
        CloseAction::HideToTray
    } else {
        CloseAction::Exit
    }
}

/// A minimized window is hidden to the tray with `minimize_to_tray` (icon shown).
pub fn minimize_hides(o: TrayOptions, icon_shown: bool) -> bool {
    o.minimize_to_tray && icon_shown
}

/// Left click toggles: a window the user can see is hidden, a hidden or
/// minimized one is shown (restored, in front).
pub fn click_hides(visible: bool, minimized: bool) -> bool {
    visible && !minimized
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TrayAction {
    /// Show / hide the window.
    Toggle,
    /// Show the window (double click: never hides).
    Show,
    /// Open the menu at the anchor point.
    Menu,
    Ignore,
}

/// What a version-4 tray notification asks for.
pub fn action(event: u32) -> TrayAction {
    match event {
        SELECT_EVENT | KEY_SELECT_EVENT => TrayAction::Toggle,
        DOUBLE_CLICK_EVENT => TrayAction::Show,
        CONTEXT_MENU_EVENT => TrayAction::Menu,
        _ => TrayAction::Ignore,
    }
}

/// Lets one toggle through per gesture: the shell may report a double click as
/// two selections and one key press as `NIN_KEYSELECT` + `NIN_SELECT`; a repeat
/// within the double-click time is dropped (the double click shows the window).
#[derive(Clone, Debug, Default)]
pub struct ClickFilter {
    last: Option<u64>,
}

impl ClickFilter {
    pub fn accept(&mut self, now_ms: u64, window_ms: u64) -> bool {
        if let Some(t) = self.last {
            if now_ms.saturating_sub(t) < window_ms {
                return false;
            }
        }
        self.last = Some(now_ms);
        true
    }
}

/// `s` shortened to `max` UTF-16 units: cut at a character boundary and ended
/// with "…" (one unit), trailing spaces dropped before it.
pub fn fit_utf16(s: &str, max: usize) -> String {
    if s.encode_utf16().count() <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut units = 0;
    for c in s.chars() {
        let n = c.len_utf16();
        if units + n > max - 1 {
            break;
        }
        out.push(c);
        units += n;
    }
    let mut out = out.trim_end().to_string();
    out.push('\u{2026}');
    out
}

/// Tooltip (§16): `Artist – Title` of the playing or paused track (the stream
/// title for radio; `display.tray_tooltip`, Faz 36), "Lorem" when stopped;
/// one line, at most [`TIP_MAX`] units.
pub fn tooltip(m: &Model) -> String {
    use crate::ui::formats::{Fields, FormatKind};
    let text = if crate::ui::fmt::is_active(m) {
        m.formats.eval(FormatKind::TrayTooltip, &Fields::of(m))
    } else {
        String::new()
    };
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let text = text.trim();
    if text.is_empty() {
        return crate::t!("app.name").to_string();
    }
    fit_utf16(text, TIP_MAX)
}

/// Native entries of the icon's menu (`menus::tray`): item `i` gets id `i + 1`,
/// separators 0; submenus are not used there and are left out. Icons are drawn
/// by the window glue (they need the graphics device).
pub fn menu_entries(menu: &Menu) -> Vec<MenuEntry> {
    menu.items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| match it.action {
            Action::Cmd(_) => Some(MenuEntry {
                id: i as u32 + 1,
                label: it.label.clone(),
                enabled: it.enabled,
                default: it.default,
                icon: None,
            }),
            Action::Separator => Some(MenuEntry {
                id: 0,
                label: String::new(),
                enabled: true,
                default: false,
                icon: None,
            }),
            Action::Submenu(_) => None,
        })
        .collect()
}

/// The command of the entry with native id `id` (see [`menu_entries`]); disabled
/// items give nothing.
pub fn menu_command(menu: &Menu, id: u32) -> Option<Cmd> {
    let i = usize::try_from(id).ok()?.checked_sub(1)?;
    match menu.items.get(i) {
        Some(it) if it.enabled => match it.action {
            Action::Cmd(c) => Some(c),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::PlayStatus;

    const OFF: TrayOptions = TrayOptions {
        minimize_to_tray: false,
        close_to_tray: false,
    };
    const MIN: TrayOptions = TrayOptions {
        minimize_to_tray: true,
        close_to_tray: false,
    };
    const CLOSE: TrayOptions = TrayOptions {
        minimize_to_tray: false,
        close_to_tray: true,
    };
    const BOTH: TrayOptions = TrayOptions {
        minimize_to_tray: true,
        close_to_tray: true,
    };

    #[test]
    fn options_from_settings() {
        let mut g = GeneralSettings::default();
        assert_eq!(TrayOptions::from_settings(&g), OFF);
        g.close_to_tray = true;
        assert_eq!(TrayOptions::from_settings(&g), CLOSE);
        g.minimize_to_tray = true;
        assert_eq!(TrayOptions::from_settings(&g), BOTH);
    }

    #[test]
    fn icon_visibility() {
        assert!(!icon_wanted(OFF, false));
        assert!(icon_wanted(OFF, true));
        assert!(icon_wanted(MIN, false));
        assert!(icon_wanted(CLOSE, false));
        assert!(icon_wanted(BOTH, true));
    }

    #[test]
    fn close_decisions() {
        assert_eq!(close_action(OFF, false), CloseAction::Exit);
        assert_eq!(close_action(OFF, true), CloseAction::Exit);
        assert_eq!(close_action(MIN, true), CloseAction::Exit);
        assert_eq!(close_action(CLOSE, true), CloseAction::HideToTray);
        assert_eq!(close_action(BOTH, true), CloseAction::HideToTray);
        // No icon (Explorer not running): really close instead of vanishing.
        assert_eq!(close_action(CLOSE, false), CloseAction::Exit);
    }

    #[test]
    fn minimize_decisions() {
        assert!(!minimize_hides(OFF, true));
        assert!(!minimize_hides(CLOSE, true));
        assert!(minimize_hides(MIN, true));
        assert!(minimize_hides(BOTH, true));
        assert!(!minimize_hides(MIN, false));
    }

    #[test]
    fn click_toggles() {
        assert!(click_hides(true, false));
        assert!(!click_hides(true, true));
        assert!(!click_hides(false, false));
        assert!(!click_hides(false, true));
        assert_eq!(action(SELECT_EVENT), TrayAction::Toggle);
        assert_eq!(action(KEY_SELECT_EVENT), TrayAction::Toggle);
        assert_eq!(action(DOUBLE_CLICK_EVENT), TrayAction::Show);
        assert_eq!(action(CONTEXT_MENU_EVENT), TrayAction::Menu);
        // Mouse moves, button downs/ups, popup open/close.
        for e in [0x200, 0x201, 0x202, 0x204, 0x205, 0x406, 0x407] {
            assert_eq!(action(e), TrayAction::Ignore, "{e:#x}");
        }
    }

    #[test]
    fn click_filter_drops_repeats_of_one_gesture() {
        let mut f = ClickFilter::default();
        assert!(f.accept(10_000, 500));
        assert!(!f.accept(10_050, 500), "second selection of a double click");
        assert!(!f.accept(10_499, 500));
        assert!(f.accept(10_500, 500));
        assert!(f.accept(20_000, 500));
        // A clock that goes backwards never panics.
        assert!(!f.accept(19_000, 500));
    }

    #[test]
    fn fitting_text() {
        assert_eq!(fit_utf16("short", 127), "short");
        assert_eq!(fit_utf16("abcdef", 4), "abc\u{2026}");
        assert_eq!(fit_utf16("ab   cdef", 6), "ab\u{2026}");
        assert_eq!(fit_utf16("abc", 0), "");
        // A surrogate pair is never split.
        let s = "ab\u{1F3B5}cd";
        assert_eq!(fit_utf16(s, 4), "ab\u{2026}");
        assert_eq!(fit_utf16(s, 5), "ab\u{1F3B5}\u{2026}");
        for max in 1..12 {
            let f = fit_utf16("x\u{1F3B5}y\u{1F3B5}z\u{1F3B5}w\u{1F3B5}", max);
            assert!(f.encode_utf16().count() <= max, "{max}: {f}");
        }
    }

    #[test]
    fn tooltip_follows_the_state() {
        let m = Model::demo(PlayStatus::Playing);
        assert_eq!(tooltip(&m), "Northern Static \u{2013} Harbour Lights");
        let m = Model::demo(PlayStatus::Paused);
        assert_eq!(tooltip(&m), "Northern Static \u{2013} Harbour Lights");
        let m = Model::demo(PlayStatus::Stopped);
        assert_eq!(tooltip(&m), "Lorem");
        assert_eq!(tooltip(&Model::new()), "Lorem");
    }

    #[test]
    fn long_tooltips_are_truncated() {
        let mut m = Model::demo(PlayStatus::Playing);
        let now = m.now.as_mut().unwrap();
        let mut info = (*now.info).clone();
        info.artist = "Ä".repeat(40);
        info.title = format!("{}\n{}", "T".repeat(60), "\u{1F3B5}".repeat(30));
        now.info = std::sync::Arc::new(info);
        let t = tooltip(&m);
        assert_eq!(t.encode_utf16().count(), TIP_MAX);
        assert!(t.ends_with('\u{2026}'), "{t}");
        assert!(t.starts_with(&format!("{} \u{2013} TTT", "Ä".repeat(40))));
        assert!(!t.contains('\n'));
    }

    fn labels(menu: &Menu) -> Vec<&str> {
        menu.items.iter().map(|i| i.label.as_str()).collect()
    }

    fn enabled(menu: &Menu) -> Vec<bool> {
        menu.items.iter().map(|i| i.enabled).collect()
    }

    /// A stopped model whose active playlist has items (the demo's).
    fn stopped_with_items() -> Model {
        let m = Model::demo(PlayStatus::Stopped);
        assert!(m.active_playlist().is_some_and(|p| !p.is_empty()));
        m
    }

    #[test]
    fn menu_per_play_state() {
        use crate::app::menus;
        let all = [
            "&Play",
            "&Next",
            "Pre&vious",
            "&Stop",
            "",
            "Show &Lorem",
            "E&xit",
        ];
        let playing = menus::tray(&Model::demo(PlayStatus::Playing));
        assert_eq!(labels(&playing)[0], "&Pause");
        assert_eq!(labels(&playing)[1..], all[1..]);
        assert_eq!(enabled(&playing), vec![true; 7]);
        let paused = menus::tray(&Model::demo(PlayStatus::Paused));
        assert_eq!(labels(&paused), all);
        assert_eq!(enabled(&paused), vec![true; 7]);
        let stopped = menus::tray(&stopped_with_items());
        assert_eq!(labels(&stopped), all);
        assert_eq!(
            enabled(&stopped),
            vec![true, true, true, false, true, true, true]
        );
        let idle = menus::tray(&Model::new());
        assert_eq!(labels(&idle), all);
        assert_eq!(
            enabled(&idle),
            vec![false, false, false, false, true, true, true]
        );
        let cmds: Vec<Option<Cmd>> = playing
            .items
            .iter()
            .map(|i| match i.action {
                Action::Cmd(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(
            cmds,
            vec![
                Some(Cmd::PlayPause),
                Some(Cmd::Next),
                Some(Cmd::Previous),
                Some(Cmd::Stop),
                None,
                Some(Cmd::ShowWindow),
                Some(Cmd::Exit),
            ]
        );
        let defaults: Vec<bool> = playing.items.iter().map(|i| i.default).collect();
        assert_eq!(
            defaults,
            vec![false, false, false, false, false, true, false]
        );
    }

    #[test]
    fn native_menu_ids() {
        let menu = crate::app::menus::tray(&Model::demo(PlayStatus::Playing));
        let entries = menu_entries(&menu);
        let ids: Vec<u32> = entries.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 0, 6, 7]);
        assert_eq!(entries[0].label, "&Pause");
        assert!(entries[0].enabled);
        assert!(entries[5].default);
        assert_eq!(menu_command(&menu, 1), Some(Cmd::PlayPause));
        assert_eq!(menu_command(&menu, 4), Some(Cmd::Stop));
        assert_eq!(menu_command(&menu, 6), Some(Cmd::ShowWindow));
        assert_eq!(menu_command(&menu, 7), Some(Cmd::Exit));
        assert_eq!(menu_command(&menu, 0), None);
        assert_eq!(menu_command(&menu, 5), None);
        assert_eq!(menu_command(&menu, 8), None);
        assert_eq!(menu_command(&menu, u32::MAX), None);
        // Disabled entries carry their state and run nothing.
        let idle = crate::app::menus::tray(&Model::new());
        let entries = menu_entries(&idle);
        assert!(!entries[0].enabled && !entries[3].enabled && entries[6].enabled);
        assert_eq!(menu_command(&idle, 1), None);
        assert_eq!(menu_command(&idle, 7), Some(Cmd::Exit));
    }
}

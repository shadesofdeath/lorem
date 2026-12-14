//! Desktop integration of the main window (README §16): the notification area
//! icon with minimize / close to tray, commands forwarded by a second instance,
//! and global hotkeys. The decisions live in `app::tray`, `app::instance` and
//! `app::hotkeys`; this is the glue between them, `sys` and [`Gui`].

use super::Gui;
use crate::app::commands::{Chord, Cmd};
use crate::app::hotkeys::{GlobalHotkeys, WindowRegistrar};
use crate::app::instance;
use crate::app::tray::{self as logic, ClickFilter, CloseAction, TrayAction, TrayOptions};
use crate::geom::Color;
use crate::sys::process;
use crate::sys::tray::{self, TrayIcon};
use crate::sys::window::{self, Event, WindowId};
use crate::{log_info, log_warn};

/// What was chosen in the icon's menu (result event of the deferred menu).
struct TrayChoice(Cmd);

pub(super) struct Desktop {
    icon: TrayIcon,
    opts: TrayOptions,
    /// The main window is hidden to the tray.
    hidden: bool,
    /// Adding the icon failed: not tried again until Explorer restarts or the
    /// options are applied again.
    icon_failed: bool,
    clicks: ClickFilter,
    hotkeys: GlobalHotkeys<WindowRegistrar>,
}

impl Desktop {
    pub(super) fn new(main: WindowId) -> Desktop {
        Desktop {
            icon: TrayIcon::new(main),
            opts: TrayOptions::default(),
            hidden: false,
            icon_failed: false,
            clicks: ClickFilter::default(),
            hotkeys: GlobalHotkeys::new(WindowRegistrar(main)),
        }
    }
}

/// Marks the main window so that a second instance finds it (after the
/// dispatcher is set, so `WM_COPYDATA` never arrives before it can be handled).
/// The demo fixture does not take part in single instance.
pub(super) fn advertise(main: WindowId, single_instance: bool) {
    if !single_instance {
        return;
    }
    let key = instance::window_key(&instance::current_mutex_name());
    if let Err(e) = process::tag_instance_window(main, key) {
        log_warn!("single instance: cannot mark the main window: {e}");
    }
}

impl Gui {
    /// Start-up: reads the options, builds the key map and registers the
    /// global hotkeys.
    pub(super) fn desktop_start(&mut self) {
        self.apply_desktop_settings();
        self.apply_shortcuts();
    }

    /// Takes `[general] minimize_to_tray` / `close_to_tray` from the settings;
    /// call again whenever settings are re-applied (Preferences, Phase 15).
    /// `[shortcuts]` (key map and global hotkeys) is [`Gui::apply_shortcuts`].
    pub(crate) fn apply_desktop_settings(&mut self) {
        let opts = TrayOptions::from_settings(&self.settings.general);
        if opts != self.desktop.opts {
            log_info!(
                "tray: minimize_to_tray = {}, close_to_tray = {} (icon {})",
                opts.minimize_to_tray,
                opts.close_to_tray,
                if logic::icon_wanted(opts, false) {
                    "always shown"
                } else {
                    "shown only while hidden to the tray"
                }
            );
        }
        self.desktop.opts = opts;
        self.desktop.icon_failed = false;
        self.sync_tray();
    }

    /// Registers `ctl.keys.global` system-wide in place of the previous set and
    /// returns the shortcuts that could not be registered, with the reason (for
    /// the shortcut editor's error line).
    pub(crate) fn apply_global_hotkeys(&mut self) -> Vec<(Chord, String)> {
        let failed = self.desktop.hotkeys.apply(&self.ctl.keys);
        for (c, why) in &failed {
            log_warn!("global shortcut {}: {why}", c.label());
        }
        if !self.desktop.hotkeys.is_empty() {
            log_info!(
                "global shortcuts: {} registered",
                self.desktop.hotkeys.len()
            );
        }
        failed
    }

    /// What the last registration of the global hotkeys refused, with the
    /// reason (the shortcut editor's error line when Preferences opens).
    pub(super) fn global_hotkey_failures(&self) -> Vec<(Chord, String)> {
        self.desktop.hotkeys.failures().to_vec()
    }

    /// Desktop events of the main window. `Some(result)` when the event was
    /// handled here, `None` when the normal handler runs (also after a look here).
    pub(super) fn desktop_event(&mut self, ev: &Event) -> Option<Option<isize>> {
        match ev {
            Event::Tray { event, x, y } => {
                self.tray_event(*event, *x, *y);
                Some(Some(0))
            }
            Event::Hotkey(id) => {
                let cmd = self.desktop.hotkeys.command(*id)?;
                self.ctl.exec(&self.gfx, cmd);
                Some(Some(0))
            }
            Event::CopyData { kind, data } if *kind == instance::COPYDATA_KIND => {
                Some(Some(self.remote_commands(data)))
            }
            Event::Custom(any) => {
                let TrayChoice(cmd) = any.downcast_ref::<TrayChoice>()?;
                self.tray_command(*cmd);
                Some(Some(0))
            }
            Event::Close => {
                let shown = self.desktop.icon.is_shown();
                match logic::close_action(self.desktop.opts, shown) {
                    CloseAction::HideToTray => {
                        self.hide_to_tray();
                        Some(Some(0))
                    }
                    CloseAction::Exit => None,
                }
            }
            Event::Size {
                minimized: true, ..
            } => {
                let shown = self.desktop.icon.is_shown();
                if !self.desktop.hidden && logic::minimize_hides(self.desktop.opts, shown) {
                    self.hide_to_tray();
                }
                None
            }
            Event::TaskbarCreated => {
                // Explorer restarted or rebuilt the notification area.
                self.desktop.icon_failed = false;
                match self.desktop.icon.recreate() {
                    Ok(true) => log_info!("tray: icon added again (TaskbarCreated)"),
                    Ok(false) => {}
                    Err(e) => log_warn!("tray: {e}"),
                }
                self.sync_tray();
                None
            }
            Event::DpiChanged { .. } | Event::DisplayChange => {
                self.desktop.icon.refresh_icon();
                None
            }
            Event::Destroy => {
                self.desktop.hotkeys.clear();
                self.remove_icon();
                process::untag_instance_window(self.main);
                None
            }
            _ => None,
        }
    }

    /// Shows or removes the icon as the options and the window state ask.
    fn sync_tray(&mut self) {
        if self.desktop.hidden && self.main.is_visible() {
            // Shown by something else meanwhile.
            self.desktop.hidden = false;
        }
        if logic::icon_wanted(self.desktop.opts, self.desktop.hidden) {
            self.show_icon();
        } else {
            self.remove_icon();
        }
    }

    fn remove_icon(&mut self) {
        if !self.desktop.icon.is_shown() {
            return;
        }
        if self.desktop.icon.hide() {
            log_info!("tray: icon removed");
        } else {
            log_warn!("tray: the shell did not confirm removing the icon");
        }
    }

    /// Adds the icon if it is not there. After a failure it is not tried again
    /// until Explorer restarts or the options are applied again.
    fn show_icon(&mut self) {
        let d = &mut self.desktop;
        if d.icon.is_shown() || d.icon_failed {
            return;
        }
        let tip = logic::tooltip(&self.ctl.m);
        match d.icon.show(&tip) {
            Ok(()) => log_info!("tray: icon shown"),
            Err(e) => {
                log_warn!("tray: {e}");
                d.icon_failed = !d.icon.is_shown();
            }
        }
    }

    /// Keeps the tooltip in step with the playing track (from `apply`).
    pub(super) fn sync_tray_tip(&mut self) {
        if self.desktop.icon.is_shown() {
            let tip = logic::tooltip(&self.ctl.m);
            self.desktop.icon.set_tip(&tip);
        }
    }

    fn tray_event(&mut self, event: u32, x: i32, y: i32) {
        let action = logic::action(event);
        if action == TrayAction::Ignore {
            return;
        }
        // A modal dialog runs over the window: bring it (and the dialog) forward.
        if !tray::is_enabled(self.main) {
            self.show_from_tray();
            return;
        }
        match action {
            TrayAction::Toggle => {
                let now = crate::sys::time::ticks_ms();
                if !self
                    .desktop
                    .clicks
                    .accept(now, u64::from(window::double_click_ms()))
                {
                    return;
                }
                if logic::click_hides(self.main.is_visible(), self.main.is_minimized()) {
                    self.hide_to_tray();
                } else {
                    self.show_from_tray();
                }
            }
            TrayAction::Show => self.show_from_tray(),
            TrayAction::Menu => self.open_tray_menu(x, y),
            TrayAction::Ignore => {}
        }
    }

    /// The icon's native menu, run from the message loop (it is modal); the
    /// choice comes back as an `Event::Custom`.
    fn open_tray_menu(&mut self, x: i32, y: i32) {
        let menu = crate::app::menus::tray(&self.ctl.m);
        let mut entries = logic::menu_entries(&menu);
        // The items' icons (Faz 49), in the native menu's text colours.
        let dark = self.ctl.u.t.dark;
        let scale = self.main.scale();
        for e in entries.iter_mut().filter(|e| e.id != 0) {
            let shapes = menu.items.get(e.id as usize - 1).and_then(|it| it.icon);
            let color = match (dark, e.enabled) {
                (true, true) => Color::hex(0xFFFFFF),
                (true, false) => Color::hex(0x787878),
                (false, true) => Color::hex(0x1A1A1A),
                (false, false) => Color::hex(0xA0A0A0),
            };
            e.icon = shapes.and_then(|s| menu_icon(&self.gfx, s, scale, color));
        }
        let main = self.main;
        window::defer(Box::new(move || {
            let id = tray::popup_menu(main, x, y, &entries)?;
            let cmd = logic::menu_command(&menu, id)?;
            Some((main, Event::Custom(Box::new(TrayChoice(cmd)))))
        }));
    }

    fn tray_command(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::ShowWindow => self.show_from_tray(),
            Cmd::Exit => {
                // Really exits, as File › Exit (close_to_tray only covers the close
                // button); the icon goes before the window.
                self.remove_icon();
                self.ctl.exec(&self.gfx, cmd);
            }
            _ => self.ctl.exec(&self.gfx, cmd),
        }
    }

    /// Hides the window (and its dialogs) to the tray.
    fn hide_to_tray(&mut self) {
        // Our popups (menus, tooltip) close first, so that showing the window
        // again does not bring stale ones back.
        self.ctl.close_menu();
        self.ctl.mouse_leave();
        self.set_tooltip(None);
        self.apply();
        self.show_icon();
        if !self.desktop.icon.is_shown() {
            // No notification area: never hide without a way back.
            return;
        }
        tray::hide_window(self.main);
        self.desktop.hidden = true;
        log_info!("tray: window hidden to the tray");
    }

    /// Shows the window again (restored, in front) with the dialogs hidden with it.
    pub(super) fn show_from_tray(&mut self) {
        tray::show_window(self.main);
        if self.desktop.hidden {
            self.desktop.hidden = false;
            log_info!("tray: window shown");
        }
        self.sync_tray();
    }

    /// `WM_COPYDATA` from a second instance: its command line, run like ours.
    /// Returns the message result (1 = taken).
    fn remote_commands(&mut self, data: &[u8]) -> isize {
        let Some(commands) = instance::decode(instance::COPYDATA_KIND, data) else {
            log_warn!(
                "single instance: ignored a malformed command message ({} bytes)",
                data.len()
            );
            return 0;
        };
        log_info!(
            "single instance: {} command(s) from a second instance",
            commands.len()
        );
        let front = instance::wants_front(&commands);
        self.run_commands(&commands);
        if front {
            self.show_from_tray();
        }
        1
    }
}

/// `shapes` drawn `16 × scale` pixels square in `color` for a native menu item.
fn menu_icon(
    gfx: &crate::sys::d2d::Gfx,
    shapes: &[crate::sys::d2d::Shape],
    scale: f32,
    color: Color,
) -> Option<tray::MenuIcon> {
    let size = (16.0 * scale).round().max(1.0) as u32;
    let target = gfx.bitmap_target(size, size).ok()?;
    target
        .draw(gfx, |cv| cv.shapes(shapes, 0.0, 0.0, scale, color))
        .ok()?;
    let bgra = target.bgra().ok()?;
    Some(tray::MenuIcon { size, bgra })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::com::ComGuard;
    use crate::sys::d2d::Gfx;
    use crate::ui::menu_icons as mi;

    /// Faz 49: the tray menu's icons are drawn at the window's scale, on a
    /// transparent background.
    #[test]
    fn tray_menu_icons_are_drawn() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let icon = menu_icon(&gfx, mi::PLAY, 1.75, Color::hex(0x1A1A1A)).expect("icon");
        assert_eq!(icon.size, 28);
        assert_eq!(icon.bgra.len(), 28 * 28 * 4);
        let inked = icon.bgra.chunks_exact(4).filter(|p| p[3] > 128).count();
        assert!(inked > 20 && inked < 28 * 28 / 2, "{inked}");
        // The corners stay transparent.
        assert_eq!(&icon.bgra[..4], &[0, 0, 0, 0]);
        let one = menu_icon(&gfx, mi::STOP, 1.0, Color::hex(0xFFFFFF)).expect("icon");
        assert_eq!(one.size, 16);
    }
}

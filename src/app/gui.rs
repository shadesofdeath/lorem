//! The windowed application: owns the render targets and the popup windows,
//! forwards window events to the [`Controller`] and applies its effects.

use super::args::{Args, Command};
use super::commands::Cmd;
use super::controller::{Controller, Effects, Tooltip};
use super::loader::{AddMode, Loader};
use super::model::{Model, PlayStatus};
use super::player::Player;
use crate::audio::engine::{Engine, Notifier};
use crate::audio::output::OutputKind;
use crate::config::Paths;
use crate::geom::{px, Rect};
use crate::log_error;
use crate::sys::d2d::{DrawOutcome, Gfx, HwndTarget};
use crate::sys::window::{self, Event, Show, WindowId, WindowKind, WindowSpec};
use crate::ui::draw::{font, Ctx, W_REGULAR};
use crate::ui::menu;
use crate::ui::state::UiState;
use crate::ui::theme::{SystemTheme, ThemeMode};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// `WM_APP` messages from background threads.
pub const APP_AUDIO: u32 = 1;
pub const APP_LOADED: u32 = 2;

/// A borderless popup window (menu level or tooltip).
struct Popup {
    win: WindowId,
    target: Option<HwndTarget>,
    /// Screen rectangle.
    rect: Rect,
    visible: bool,
}

impl Popup {
    fn create(owner: WindowId) -> Option<Popup> {
        let win = window::create(&WindowSpec {
            kind: WindowKind::Popup { transparent: false },
            title: "",
            owner: Some(owner),
            client_size: (1, 1),
            min_client: (0, 0),
            popup_rect: Some(Rect::new(0, 0, 1, 1)),
        })
        .map_err(|e| log_error!("popup creation failed: {e}"))
        .ok()?;
        Some(Popup {
            win,
            target: None,
            rect: Rect::default(),
            visible: false,
        })
    }

    fn place(&mut self, r: Rect) {
        if self.rect != r || !self.visible {
            self.win.set_popup_rect(r, true);
            if let Some(t) = &self.target {
                t.resize(r.w, r.h);
            }
            self.rect = r;
            self.visible = true;
        }
        self.win.invalidate();
    }

    fn hide(&mut self) {
        if self.visible {
            self.win.show(Show::Hide);
            self.visible = false;
        }
    }
}

pub struct Gui {
    pub gfx: Gfx,
    pub main: WindowId,
    target: Option<HwndTarget>,
    software: bool,
    pub ctl: Controller,
    popups: Vec<Popup>,
    tip: Option<Popup>,
    tip_text: Option<Tooltip>,
    /// Set while an `APP_AUDIO` message is queued (coalesces engine wake-ups).
    audio_posted: Arc<AtomicBool>,
    loader: Loader,
}

impl Gui {
    fn refresh_art(&mut self) {
        self.ctl.u.art = crate::ui::snapshot::art_image(&self.gfx, &self.ctl.m, &self.ctl.f);
    }

    /// Client origin in screen pixels.
    fn origin(&self) -> (i32, i32) {
        self.main.client_to_screen(0, 0)
    }

    /// Menus stay inside the work area of the window's monitor.
    fn update_menu_bounds(&mut self) {
        let wr = self.main.window_rect();
        let work = window::work_area_at(wr.x + wr.w / 2, wr.y + wr.h / 2);
        let (ox, oy) = self.origin();
        self.ctl.menu_bounds = Some(work.offset(-ox, -oy));
    }

    fn relayout(&mut self, w: i32, h: i32) {
        self.ctl.layout(&self.gfx, w, h);
        self.refresh_art();
        self.update_grip();
        self.main.invalidate();
    }

    fn update_grip(&self) {
        let grip = match (&self.ctl.f.status, self.ctl.u.maximized) {
            (Some(sl), false) => sl.grip,
            _ => Rect::default(),
        };
        self.main.set_grip_rect(grip);
    }

    fn apply_theme(&mut self) {
        self.ctl.u.system = SystemTheme::read();
        let mode = self.ctl.u.theme_mode;
        self.ctl.u.set_theme(mode);
        self.apply_titlebar();
        self.refresh_art();
        self.main.invalidate();
        for p in &self.popups {
            p.win.invalidate();
        }
    }

    fn apply_titlebar(&self) {
        let t = &self.ctl.u.t;
        self.main.set_titlebar_theme(t.dark, Some(t.caption));
    }

    fn set_scale(&mut self, scale: f32) {
        if (scale - self.ctl.u.scale).abs() > f32::EPSILON {
            self.ctl.close_menu();
            self.gfx.clear_fonts();
            self.ctl.u.set_scale(scale);
            self.ctl.u.invalidate_lists();
        }
    }

    fn paint(&mut self) {
        if self.main.is_minimized() {
            return;
        }
        if self.target.is_none() {
            self.target = self.gfx.hwnd_target(self.main, self.software).ok();
        }
        let Some(target) = &self.target else {
            return;
        };
        let clip = window::paint_rect().filter(|r| !r.is_empty());
        let (m, u, f) = (&self.ctl.m, &self.ctl.u, &self.ctl.f);
        let outcome = target.draw(&self.gfx, |c| {
            if let Some(r) = clip {
                c.push_clip(r);
            }
            crate::ui::paint::paint_main(c, m, u, f);
            if clip.is_some() {
                c.pop_clip();
            }
        });
        if outcome == DrawOutcome::Recreate {
            self.target = None;
            self.main.invalidate();
        }
    }

    fn paint_popup(&mut self, idx: usize) {
        let Gui {
            gfx,
            ctl,
            popups,
            software,
            ..
        } = self;
        let Some(om) = &ctl.menu else {
            return;
        };
        let Some(level) = om.stack.levels.get(idx) else {
            return;
        };
        let Some(p) = popups.get_mut(idx) else {
            return;
        };
        if p.target.is_none() {
            p.target = gfx.hwnd_target(p.win, *software).ok();
        }
        let Some(t) = &p.target else {
            return;
        };
        let r = level.layout.rect;
        let local = level.layout.translated(-r.x, -r.y);
        let underline = om.stack.keyboard || ctl.u.mnemonics;
        let (tokens, scale) = (&ctl.u.t, ctl.u.scale);
        if t.draw(gfx, |c| {
            let cx = Ctx::new(c, tokens, scale);
            menu::draw(&cx, &level.menu, &local, level.hot, underline);
        }) == DrawOutcome::Recreate
        {
            p.target = None;
            p.win.invalidate();
        }
    }

    fn paint_tip(&mut self) {
        let Gui {
            gfx,
            ctl,
            tip,
            tip_text,
            software,
            ..
        } = self;
        let (Some(p), Some(tt)) = (tip.as_mut(), tip_text.as_ref()) else {
            return;
        };
        if p.target.is_none() {
            p.target = gfx.hwnd_target(p.win, *software).ok();
        }
        let Some(t) = &p.target else {
            return;
        };
        let s = ctl.u.scale;
        let tokens = &ctl.u.t;
        let r = Rect::new(0, 0, p.rect.w, p.rect.h);
        if t.draw(gfx, |c| {
            let cx = Ctx::new(c, tokens, s);
            c.fill(r, tokens.menu_bg);
            c.frame(r, tokens.menu_border, 1);
            let inner = r.inset(1, px(6, s) + 1, 1, px(6, s) + 1);
            cx.text(&tt.text, inner, tokens.text);
        }) == DrawOutcome::Recreate
        {
            p.target = None;
            p.win.invalidate();
        }
    }

    fn sync_popups(&mut self) {
        let (ox, oy) = self.origin();
        let rects: Vec<Rect> = self
            .ctl
            .menu
            .as_ref()
            .map(|om| {
                om.stack
                    .levels
                    .iter()
                    .map(|l| l.layout.rect.offset(ox, oy))
                    .collect()
            })
            .unwrap_or_default();
        for (i, r) in rects.iter().enumerate() {
            if self.popups.len() <= i {
                match Popup::create(self.main) {
                    Some(p) => self.popups.push(p),
                    None => break,
                }
            }
            if let Some(p) = self.popups.get_mut(i) {
                p.place(*r);
            }
        }
        for p in self.popups.iter_mut().skip(rects.len()) {
            p.hide();
        }
    }

    fn set_tooltip(&mut self, t: Option<Tooltip>) {
        let Some(t) = t else {
            if let Some(p) = self.tip.as_mut() {
                p.hide();
            }
            self.tip_text = None;
            return;
        };
        if self.tip.is_none() {
            self.tip = Popup::create(self.main);
        }
        let s = self.ctl.u.scale;
        let tw = self.gfx.measure(&t.text, font(s, W_REGULAR)).ceil() as i32;
        let w = tw + 2 * px(6, s) + 2;
        let h = px(16, s) + 2 * px(4, s) + 2;
        let (ox, oy) = self.origin();
        let mut r = Rect::new(t.x + ox, t.y + oy, w, h);
        let work = window::work_area_at(r.x, r.y);
        if r.right() > work.right() {
            r.x = (work.right() - w).max(work.x);
        }
        if r.bottom() > work.bottom() {
            r.y = (r.y - h - px(24, s)).max(work.y);
        }
        self.tip_text = Some(t);
        if let Some(p) = self.tip.as_mut() {
            p.place(r);
        }
    }

    fn update_title(&self) {
        self.main
            .set_title(&crate::ui::fmt::window_title(&self.ctl.m));
    }

    fn platform(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Exit => self.main.destroy(),
            Cmd::AlwaysOnTop => self.main.set_topmost(self.ctl.env.always_on_top),
            Cmd::ThemeSystem | Cmd::ThemeLight | Cmd::ThemeDark => {
                self.apply_titlebar();
                for p in &self.popups {
                    p.win.invalidate();
                }
            }
            // Later phases: dialogs, shell, clipboard, playlist persistence …
            _ => {}
        }
    }

    fn apply(&mut self) {
        let fx: Effects = self.ctl.take_effects();
        if fx.relayout {
            self.update_grip();
        }
        if fx.art {
            self.refresh_art();
            if let Some(a) = &self.ctl.f.a {
                self.main.invalidate_rect(a.art);
            }
        }
        if fx.title {
            self.update_title();
        }
        if fx.redraw_all {
            self.main.invalidate();
        } else {
            for r in &fx.dirty {
                self.main.invalidate_rect(*r);
            }
        }
        match fx.capture {
            Some(true) if !self.main.has_capture() => self.main.set_capture(),
            Some(false) if self.main.has_capture() => WindowId::release_capture(),
            _ => {}
        }
        if let Some(c) = fx.cursor {
            self.main.set_cursor(c);
        }
        for (id, t) in &fx.timers {
            match t {
                Some(ms) => self.main.set_timer(*id, *ms),
                None => self.main.kill_timer(*id),
            }
        }
        if fx.menus {
            self.sync_popups();
        }
        if let Some(t) = fx.tooltip {
            self.set_tooltip(t);
        }
        for cmd in fx.platform {
            self.platform(cmd);
        }
        if let Some(text) = fx.alert {
            let owner = self.main;
            window::defer(Box::new(move || {
                window::message_box(Some(owner), "Lorem", &text, window::MessageKind::Error);
                None
            }));
        }
    }

    /// Command-line commands (§16): files are loaded in the background.
    fn run_commands(&mut self, commands: &[Command]) {
        let paths = |f: &[String]| f.iter().map(PathBuf::from).collect::<Vec<_>>();
        for c in commands {
            match c {
                Command::Open(f) => self.loader.load(paths(f), AddMode::Open),
                Command::Add(f) => self.loader.load(paths(f), AddMode::Add),
                Command::Enqueue(f) => self.loader.load(paths(f), AddMode::Enqueue),
                Command::Play => self.ctl.exec(&self.gfx, Cmd::Play),
                Command::Pause => self.ctl.exec(&self.gfx, Cmd::Pause),
                Command::PlayPause => self.ctl.exec(&self.gfx, Cmd::PlayPause),
                Command::Stop => self.ctl.exec(&self.gfx, Cmd::Stop),
                Command::Next => self.ctl.exec(&self.gfx, Cmd::Next),
                Command::Prev => self.ctl.exec(&self.gfx, Cmd::Previous),
            }
        }
        self.apply();
    }

    fn on_event(&mut self, id: WindowId, ev: Event) -> Option<isize> {
        if id != self.main {
            if let Event::Paint = ev {
                if let Some(i) = self.popups.iter().position(|p| p.win == id) {
                    self.paint_popup(i);
                } else if self.tip.as_ref().is_some_and(|p| p.win == id) {
                    self.paint_tip();
                }
                return Some(0);
            }
            return None;
        }
        let r = match ev {
            Event::Paint => {
                self.paint();
                Some(0)
            }
            Event::Size {
                w,
                h,
                minimized,
                maximized,
            } => {
                self.ctl.close_menu();
                if !minimized {
                    self.ctl.u.maximized = maximized;
                    if let Some(t) = &self.target {
                        t.resize(w, h);
                    }
                    self.update_menu_bounds();
                    self.relayout(w, h);
                }
                None
            }
            Event::Moved => {
                self.update_menu_bounds();
                None
            }
            Event::DpiChanged { dpi } => {
                self.set_scale(dpi as f32 / 96.0);
                None
            }
            Event::MouseMove { x, y, mods } => {
                self.ctl.mouse_move(&self.gfx, x, y, mods);
                Some(0)
            }
            Event::MouseLeave => {
                self.ctl.mouse_leave();
                Some(0)
            }
            Event::MouseDown {
                button,
                x,
                y,
                mods,
                double,
            } => {
                self.main.focus();
                self.ctl.mouse_down(&self.gfx, button, x, y, mods, double);
                Some(0)
            }
            Event::MouseUp { button, x, y, mods } => {
                self.ctl.mouse_up(&self.gfx, button, x, y, mods);
                Some(0)
            }
            Event::Wheel { delta, x, y, mods } => {
                self.ctl.wheel(&self.gfx, delta, x, y, mods);
                Some(0)
            }
            Event::KeyDown {
                vk, mods, repeat, ..
            } => {
                self.ctl.key_down(&self.gfx, vk, mods, repeat);
                // DefWindowProc still sees system keys (Alt+F4, Alt+Space).
                None
            }
            Event::KeyUp { vk, .. } => {
                self.ctl.key_up(&self.gfx, vk);
                None
            }
            Event::Char(c) => {
                self.ctl.char(&self.gfx, c);
                Some(0)
            }
            Event::SysChar(c) => {
                self.ctl.sys_char(&self.gfx, c);
                Some(0)
            }
            Event::SetFocus => {
                self.ctl.focus_changed(true);
                None
            }
            Event::KillFocus => {
                self.ctl.focus_changed(false);
                None
            }
            Event::Activate(false) | Event::ActivateApp(false) | Event::CancelMode => {
                self.ctl.close_menu();
                None
            }
            Event::CaptureLost => {
                self.ctl.capture_lost();
                None
            }
            Event::Timer(t) => {
                self.ctl.timer(&self.gfx, t);
                Some(0)
            }
            Event::App { msg: APP_AUDIO, .. } => {
                self.audio_posted.store(false, Ordering::Release);
                self.ctl.audio_wake(&self.gfx);
                Some(0)
            }
            Event::App {
                msg: APP_LOADED, ..
            } => {
                for l in self.loader.take() {
                    self.ctl.add_loaded(&self.gfx, l);
                }
                Some(0)
            }
            Event::SettingChange(s) => {
                if s == "ImmersiveColorSet" || s.is_empty() {
                    self.apply_theme();
                }
                self.ctl.menu_delay_ms = window::menu_show_delay_ms();
                self.ctl.wheel_lines = window::wheel_scroll_lines();
                None
            }
            Event::ThemeChanged => {
                self.apply_theme();
                None
            }
            Event::Destroy => {
                window::quit(0);
                None
            }
            _ => None,
        };
        self.apply();
        r
    }
}

pub fn run(args: &Args, _paths: &Paths) -> i32 {
    let _ole = crate::sys::com::OleGuard::init();
    let gfx = match Gfx::new() {
        Ok(g) => g,
        Err(e) => {
            log_error!("graphics init failed: {e}");
            return 1;
        }
    };
    let main = match window::create(&WindowSpec {
        kind: WindowKind::Main,
        title: "Lorem",
        owner: None,
        client_size: (1280, 769),
        min_client: (800, 469),
        popup_rect: None,
    }) {
        Ok(w) => w,
        Err(e) => {
            log_error!("window creation failed: {e}");
            return 1;
        }
    };
    let m = if args.fixture_demo {
        Model::demo(PlayStatus::Playing)
    } else {
        Model::new()
    };
    let mut u = UiState::new(ThemeMode::System, SystemTheme::read());
    u.set_scale(main.scale());
    let software = matches!(args.render.as_deref(), Some("software"));
    let mut ctl = Controller::new(m, u);
    ctl.menu_delay_ms = window::menu_show_delay_ms();
    ctl.wheel_lines = window::wheel_scroll_lines();
    // Audio engine: WASAPI, or the silent null output with LOREM_NULL_OUTPUT=1.
    let audio_posted = Arc::new(AtomicBool::new(false));
    let poster = main.poster();
    let notify: Notifier = {
        let flag = Arc::clone(&audio_posted);
        Arc::new(move || {
            if !flag.swap(true, Ordering::AcqRel) {
                poster.post(APP_AUDIO, 0, 0);
            }
        })
    };
    if !args.fixture_demo {
        match Engine::new(OutputKind::from_env(), notify) {
            Ok(e) => ctl.player = Player::new(Some(Box::new(e))),
            Err(e) => log_error!("audio engine: {e}"),
        }
    }
    let mut gui = Gui {
        gfx,
        main,
        target: None,
        software,
        ctl,
        popups: Vec::new(),
        tip: None,
        tip_text: None,
        audio_posted,
        loader: Loader::new(Some((poster, APP_LOADED))),
    };
    gui.apply_theme();
    let (w, h) = main.client_size();
    gui.update_menu_bounds();
    gui.relayout(w, h);
    gui.update_title();
    gui.run_commands(&args.commands);
    window::set_dispatcher(Box::new(move |id, ev| gui.on_event(id, ev)));
    main.show(Show::Normal);
    let code = window::run_message_loop();
    window::clear_dispatcher();
    code
}

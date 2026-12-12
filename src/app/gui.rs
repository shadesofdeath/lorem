//! The windowed application: owns the model, the UI state and the render target.

use super::args::Args;
use super::model::{Model, PlayStatus};
use crate::config::Paths;
use crate::log_error;
use crate::sys::d2d::{DrawOutcome, Gfx, HwndTarget};
use crate::sys::window::{self, Event, Show, WindowId, WindowKind, WindowSpec};
use crate::ui::frame::Frame;
use crate::ui::state::UiState;
use crate::ui::theme::{SystemTheme, ThemeMode};

pub struct Gui {
    pub gfx: Gfx,
    pub main: WindowId,
    target: Option<HwndTarget>,
    software: bool,
    pub m: Model,
    pub u: UiState,
    pub frame: Frame,
    pub size: (i32, i32),
}

impl Gui {
    fn measure_frame(&mut self) {
        let s = self.u.scale;
        let gfx = &self.gfx;
        let measure = |t: &str, w: u16| gfx.measure(t, crate::ui::draw::font(s, w));
        self.u.prepare(&self.m);
        self.frame =
            crate::ui::frame::compute(&self.m, &self.u, self.size.0, self.size.1, &measure);
    }

    fn refresh_art(&mut self) {
        self.u.art = crate::ui::snapshot::art_image(&self.gfx, &self.m, &self.frame);
    }

    pub fn relayout(&mut self) {
        self.measure_frame();
        self.refresh_art();
        self.main.invalidate();
    }

    fn apply_theme(&mut self) {
        self.u.system = SystemTheme::read();
        let mode = self.u.theme_mode;
        self.u.set_theme(mode);
        self.main
            .set_titlebar_theme(self.u.t.dark, Some(self.u.t.caption));
        self.main.invalidate();
    }

    fn set_scale(&mut self, scale: f32) {
        if (scale - self.u.scale).abs() > f32::EPSILON {
            self.gfx.clear_fonts();
            self.u.set_scale(scale);
            self.u.invalidate_lists();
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
        let (m, u, f) = (&self.m, &self.u, &self.frame);
        if target.draw(&self.gfx, |c| crate::ui::paint::paint_main(c, m, u, f))
            == DrawOutcome::Recreate
        {
            self.target = None;
            self.main.invalidate();
        }
    }

    fn update_title(&self) {
        self.main.set_title(&crate::ui::fmt::window_title(&self.m));
    }

    fn on_event(&mut self, ev: Event) -> Option<isize> {
        match ev {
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
                if minimized {
                    return None;
                }
                self.size = (w, h);
                self.u.maximized = maximized;
                if let Some(t) = &self.target {
                    t.resize(w, h);
                }
                self.relayout();
                None
            }
            Event::DpiChanged { dpi } => {
                self.set_scale(dpi as f32 / 96.0);
                None
            }
            Event::SettingChange(s) => {
                if s == "ImmersiveColorSet" || s.is_empty() {
                    self.apply_theme();
                }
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
        }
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
    let mut gui = Gui {
        gfx,
        main,
        target: None,
        software,
        m,
        u,
        frame: Frame::default(),
        size: main.client_size(),
    };
    gui.apply_theme();
    gui.relayout();
    gui.update_title();
    window::set_dispatcher(Box::new(move |id, ev| {
        if id != gui.main {
            return None;
        }
        gui.on_event(ev)
    }));
    main.show(Show::Normal);
    let code = window::run_message_loop();
    window::clear_dispatcher();
    code
}

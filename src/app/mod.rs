//! Application entry point and top-level state.

use crate::config::Paths;
use crate::geom::Color;
use crate::sys::d2d::Gfx;
use crate::sys::window::{self, Event, Show, WindowKind, WindowSpec};
use crate::util::log::{self, Level};
use crate::{log_error, log_info};

/// Runs the application; returns the process exit code.
pub fn run() -> i32 {
    let paths = Paths::resolve();
    paths.ensure();
    log::init(&paths.logs_dir(), Level::Info);
    log_info!("Lorem {} starting", crate::build_info::VERSION);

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
    let mut target = gfx.hwnd_target(main, false).ok();
    window::set_dispatcher(Box::new(move |id, ev| {
        if id != main {
            return None;
        }
        match ev {
            Event::Paint => {
                if target.is_none() {
                    target = gfx.hwnd_target(main, false).ok();
                }
                if let Some(t) = &target {
                    let outcome = t.draw(&gfx, |c| c.clear(Color::hex(0xF0F0F0)));
                    if outcome == crate::sys::d2d::DrawOutcome::Recreate {
                        target = None;
                    }
                }
                Some(0)
            }
            Event::Size { w, h, .. } => {
                if let Some(t) = &target {
                    t.resize(w, h);
                }
                None
            }
            Event::Destroy => {
                window::quit(0);
                None
            }
            _ => None,
        }
    }));
    main.show(Show::Normal);
    let code = window::run_message_loop();
    window::clear_dispatcher();
    log_info!("Lorem exiting ({code})");
    code
}

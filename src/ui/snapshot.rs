//! Snapshot mode (§20.2): renders the main window into a WIC bitmap and writes a PNG.

use super::frame::{self, Frame};
use super::hit::Hit;
use super::hittest::hit_test;
use super::paint::paint_main;
use super::state::UiState;
use super::theme::{SystemTheme, ThemeMode};
use crate::app::args::SnapshotOpts;
use crate::app::model::{Model, PlayStatus};
use crate::sys::d2d::{Gfx, PixelImage};

/// Builds the model + UI state described by the options (shared with tests).
pub fn build_state(gfx: &Gfx, o: &SnapshotOpts) -> (Model, UiState) {
    let mut m = if o.fixture {
        Model::demo(o.state)
    } else {
        Model::new()
    };
    if !o.fixture {
        m.status = PlayStatus::Stopped;
    }
    let theme = match o.theme {
        ThemeMode::System => ThemeMode::Light,
        t => t,
    };
    let mut u = UiState::new(theme, SystemTheme::default());
    u.layout = o.layout;
    u.set_scale(o.scale);
    if let Some(w) = o.side_w {
        u.a.side_w = w;
    }
    if let Some(h) = o.art_h {
        u.a.art_h = h;
    }
    if let Some(t) = o.tab {
        if t < m.playlists.len() {
            m.active = t;
        }
    }
    if let Some(p) = m.playlists.get_mut(m.active) {
        if let Some(sel) = &o.select {
            p.clear_selection();
            for &i in sel {
                p.set_selected(i, true);
            }
            if let Some(&first) = sel.first() {
                p.focus = Some(first);
                p.anchor = Some(first);
            }
        }
        if let Some(f) = o.focus {
            if f < p.len() {
                p.focus = Some(f);
            }
        }
    }
    if let Some(p) = o.pane {
        u.pane = p;
    }
    u.mnemonics = o.alt;
    u.prepare(&m);
    let (w, h) = o.size;
    let f = compute_frame(gfx, &m, &u, w, h);
    u.art = art_image(gfx, &m, &f);
    (m, u)
}

pub fn compute_frame(gfx: &Gfx, m: &Model, u: &UiState, w: i32, h: i32) -> Frame {
    let s = u.scale;
    let measure = |t: &str, wt: u16| gfx.measure(t, super::draw::font(s, wt));
    frame::compute(m, u, w, h, &measure)
}

/// Cover for the art panel: the playing track while playing/paused, otherwise
/// the focused (or first selected) track of the active playlist.
pub fn art_track(m: &Model) -> Option<u32> {
    if m.status != PlayStatus::Stopped {
        if let Some(n) = &m.now {
            return Some(n.track);
        }
    }
    let p = m.active_playlist()?;
    let i = p.focus.or_else(|| p.first_selected())?;
    p.items.get(i).copied()
}

pub fn art_image(gfx: &Gfx, m: &Model, f: &Frame) -> Option<PixelImage> {
    let a = f.a.as_ref()?;
    let id = art_track(m)?;
    let t = m.track(id)?;
    let spec = crate::app::fixture::cover_for(t.art_key)?;
    let size = a.art_image.w.max(1) as u32;
    super::art::render_cover(gfx, &spec, size, t.art_key ^ ((size as u64) << 48))
}

pub fn render(gfx: &Gfx, o: &SnapshotOpts) -> crate::sys::SysResult<crate::sys::d2d::BitmapTarget> {
    let (m, mut u) = build_state(gfx, o);
    let (w, h) = o.size;
    let f = compute_frame(gfx, &m, &u, w, h);
    if let Some((x, y)) = o.hover {
        u.hover = hit_test(&m, &u, &f, x, y);
    }
    if let Some((x, y)) = o.press {
        let hit = hit_test(&m, &u, &f, x, y);
        u.pressed = hit;
        u.hover = hit;
        if hit == Hit::ScrollThumb {
            u.scroll_drag = true;
        }
    }
    let target = gfx.bitmap_target(w.max(1) as u32, h.max(1) as u32)?;
    target.draw(gfx, |c| paint_main(c, &m, &u, &f))?;
    Ok(target)
}

/// Entry point of `--snapshot`; returns the process exit code.
pub fn run(o: &SnapshotOpts) -> i32 {
    let _com = crate::sys::com::ComGuard::mta();
    let gfx = match Gfx::new() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("snapshot: graphics init failed: {e}");
            return 2;
        }
    };
    match render(&gfx, o).and_then(|t| t.save_png(&gfx, &o.out)) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("snapshot: {e}");
            1
        }
    }
}

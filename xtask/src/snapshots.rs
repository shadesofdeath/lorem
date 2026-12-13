//! `cargo xtask snapshots <dir> [filter|--golden]` — renders the §20.4 review matrix
//! (`--golden`: only the images kept in `tests/golden/`), plus scripted snapshots
//! that drive the input controller with real mouse / keyboard sequences.

use lorem::app::args;
use lorem::app::controller::Controller;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::sys::window::{Mods, MouseButton};
use lorem::ui::snapshot::{matrix_opts, GOLDEN, MATRIX};
use std::path::Path;

type Script = fn(&mut Controller, &Gfx);

const CTRL: Mods = Mods {
    ctrl: true,
    shift: false,
    alt: false,
};
const SHIFT: Mods = Mods {
    ctrl: false,
    shift: true,
    alt: false,
};

fn click(c: &mut Controller, g: &Gfx, x: i32, y: i32, mods: Mods) {
    c.mouse_move(g, x, y, mods);
    c.mouse_down(g, MouseButton::Left, x, y, mods, false);
    c.mouse_up(g, MouseButton::Left, x, y, mods);
}

fn right_click(c: &mut Controller, g: &Gfx, x: i32, y: i32) {
    c.mouse_down(g, MouseButton::Right, x, y, Mods::NONE, false);
    c.mouse_up(g, MouseButton::Right, x, y, Mods::NONE);
}

/// Y of item `i` in the first group at 1280×769.
fn row(i: i32) -> i32 {
    129 + 19 * i
}

fn ctrl_shift_selection(c: &mut Controller, g: &Gfx) {
    click(c, g, 700, row(1), Mods::NONE);
    click(c, g, 700, row(3), CTRL);
    click(c, g, 700, row(5), SHIFT);
    click(c, g, 700, row(8), CTRL);
    c.mouse_move(g, 700, 600, Mods::NONE);
}

fn wheel_scrolled(c: &mut Controller, g: &Gfx) {
    for _ in 0..3 {
        c.wheel(g, -120, 700, 400, Mods::NONE);
    }
    c.mouse_move(g, 700, 400, Mods::NONE);
}

fn end_key(c: &mut Controller, g: &Gfx) {
    c.key_down(g, 0x23, Mods::NONE, false);
}

fn splitters_dragged(c: &mut Controller, g: &Gfx) {
    c.mouse_down(g, MouseButton::Left, 262, 400, Mods::NONE, false);
    c.mouse_move(g, 332, 400, Mods::NONE);
    c.mouse_up(g, MouseButton::Left, 332, 400, Mods::NONE);
    let hs = c.f.a.as_ref().map(|a| a.hsplit).unwrap_or_default();
    c.mouse_down(g, MouseButton::Left, 100, hs.y + 2, Mods::NONE, false);
    c.mouse_move(g, 100, hs.y + 62, Mods::NONE);
    c.mouse_up(g, MouseButton::Left, 100, hs.y + 62, Mods::NONE);
    c.mouse_move(g, 700, 700, Mods::NONE);
}

fn second_tab(c: &mut Controller, g: &Gfx) {
    let r = c.f.tabs.get(1).copied().unwrap_or_default();
    click(c, g, r.x + r.w / 2, r.y + r.h / 2, Mods::NONE);
    c.mouse_move(g, 700, 700, Mods::NONE);
}

fn button_focus(c: &mut Controller, g: &Gfx) {
    c.key_down(g, 0x09, Mods::NONE, false);
    c.key_down(g, 0x27, Mods::NONE, false);
}

fn combo_focus(c: &mut Controller, g: &Gfx) {
    c.key_down(g, 0x09, SHIFT, false);
}

fn queued(c: &mut Controller, g: &Gfx) {
    for r in [6, 8, 4] {
        right_click(c, g, 700, row(r));
        let item = c
            .menu
            .as_ref()
            .and_then(|m| m.stack.levels.first())
            .and_then(|l| l.layout.items.get(1))
            .copied()
            .unwrap_or_default();
        click(c, g, item.x + 30, item.y + 5, Mods::NONE);
    }
    c.mouse_move(g, 700, 700, Mods::NONE);
}

fn stop_button(c: &mut Controller, g: &Gfx) {
    let b = c.f.toolbar.buttons[0];
    click(c, g, b.x + 12, b.y + 11, Mods::NONE);
    c.mouse_move(g, 700, 700, Mods::NONE);
}

/// (file name, matrix entry it starts from, script).
pub const SCRIPTS: &[(&str, &str, Script)] = &[
    (
        "a-light-script-ctrl-shift",
        "a-light-playing",
        ctrl_shift_selection,
    ),
    (
        "a-dark-script-ctrl-shift",
        "a-dark-playing",
        ctrl_shift_selection,
    ),
    ("a-light-script-wheel", "a-light-playing", wheel_scrolled),
    ("a-light-script-end", "a-light-playing", end_key),
    ("a-dark-script-end", "a-dark-playing", end_key),
    (
        "a-light-script-splitters",
        "a-light-playing",
        splitters_dragged,
    ),
    ("a-light-script-tab", "a-light-playing", second_tab),
    ("a-light-script-btn-focus", "a-light-playing", button_focus),
    ("a-dark-script-btn-focus", "a-dark-playing", button_focus),
    ("a-light-script-combo-focus", "a-light-playing", combo_focus),
    ("a-dark-script-combo-focus", "a-dark-playing", combo_focus),
    ("a-light-script-queue", "a-light-playing", queued),
    ("a-dark-script-queue", "a-dark-playing", queued),
    ("a-light-script-stop", "a-light-playing", stop_button),
];

pub fn run(root: &Path, rest: &[String]) -> Result<(), String> {
    let dir = rest
        .first()
        .map(|d| root.join(d))
        .unwrap_or_else(|| root.join("scratch").join("snapshots"));
    let filter = rest.get(1).cloned().unwrap_or_default();
    let golden = filter == "--golden";
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let _com = ComGuard::mta();
    let gfx = Gfx::new().map_err(|e| e.to_string())?;
    let mut n = 0;
    for (name, argline) in MATRIX {
        if golden {
            if !GOLDEN.contains(name) {
                continue;
            }
        } else if !filter.is_empty() && !name.contains(filter.as_str()) {
            continue;
        }
        let out = dir.join(format!("{name}.png"));
        let mut argv: Vec<String> = vec!["--snapshot".into(), out.display().to_string()];
        argv.extend(argline.split_whitespace().map(String::from));
        argv.extend(["--fixture".into(), "demo".into()]);
        let parsed = args::parse(argv);
        if !parsed.errors.is_empty() {
            return Err(format!("{name}: {:?}", parsed.errors));
        }
        let Some(opts) = parsed.snapshot else {
            return Err(format!("{name}: no snapshot options"));
        };
        let target = lorem::ui::snapshot::render(&gfx, &opts).map_err(|e| e.to_string())?;
        target.save_png(&gfx, &out).map_err(|e| e.to_string())?;
        n += 1;
    }
    if !golden {
        for (name, base, script) in SCRIPTS {
            if !filter.is_empty() && !name.contains(filter.as_str()) {
                continue;
            }
            let out = dir.join(format!("{name}.png"));
            let opts = matrix_opts(base, &out).ok_or_else(|| format!("{name}: no base {base}"))?;
            let mut ctl = lorem::ui::snapshot::controller(&gfx, &opts);
            script(&mut ctl, &gfx);
            let target = lorem::ui::snapshot::render_controller(&gfx, &mut ctl)
                .map_err(|e| e.to_string())?;
            target.save_png(&gfx, &out).map_err(|e| e.to_string())?;
            n += 1;
        }
    }
    println!("{n} snapshots → {}", dir.display());
    Ok(())
}

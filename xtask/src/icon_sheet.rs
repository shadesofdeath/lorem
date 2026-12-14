//! `cargo xtask icon-sheet [OUT.png]`: every menu icon (`lorem::ui::menu_icons::ALL`)
//! with its name, at 100, 150 and 200 %, on the light and the dark menu colours: the
//! sheet to look at after changing `scripts/menu-icons.py` (Faz 49).

use std::path::{Path, PathBuf};

use lorem::geom::{Color, Rect};
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::{Font, Gfx, TextStyle};
use lorem::ui::menu_icons::ALL;

const COLS: usize = 5;
const CELL_W: i32 = 150;
const CELL_H: i32 = 58;
const SCALES: [f32; 3] = [1.0, 1.5, 2.0];

pub fn run(root: &Path, args: &[String]) -> Result<(), String> {
    let out = args
        .first()
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target").join("menu-icons.png"));
    let _com = ComGuard::mta();
    let gfx = Gfx::new().map_err(|e| e.to_string())?;
    let rows = ALL.len().div_ceil(COLS) as i32;
    let half = COLS as i32 * CELL_W;
    let (w, h) = (2 * half, rows * CELL_H);
    let target = gfx
        .bitmap_target(w as u32, h as u32)
        .map_err(|e| e.to_string())?;
    target
        .draw(&gfx, |cv| {
            for (side, (bg, fg, sub)) in [
                (0xFFFFFF, 0x1B1B1B, 0x6B6B6B),
                (0x2B2B2B, 0xE6E6E6, 0x9E9E9E),
            ]
            .into_iter()
            .enumerate()
            {
                let x0 = side as i32 * half;
                cv.fill(Rect::new(x0, 0, half, h), Color::hex(bg));
                for (i, (name, shapes)) in ALL.iter().enumerate() {
                    let cx = x0 + (i % COLS) as i32 * CELL_W + 8;
                    let cy = (i / COLS) as i32 * CELL_H + 4;
                    let style = TextStyle::new(Font::new(11.0, 400), Color::hex(sub));
                    cv.text(name, Rect::new(cx, cy, CELL_W - 12, 14), &style);
                    let mut x = cx;
                    for s in SCALES {
                        let size = (16.0 * s).round() as i32;
                        cv.shapes(shapes, x as f32, (cy + 18) as f32, s, Color::hex(fg));
                        x += size + 10;
                    }
                }
            }
        })
        .map_err(|e| e.to_string())?;
    target.save_png(&gfx, &out).map_err(|e| e.to_string())?;
    println!("{} icons → {}", ALL.len(), out.display());
    Ok(())
}

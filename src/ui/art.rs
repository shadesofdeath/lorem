//! Album art panel drawing and fixture cover rendering.

use crate::app::fixture::CoverSpec;
use crate::geom::Rect;
use crate::sys::d2d::{Align, Gfx, PixelImage, Shape};
use crate::ui::draw::Ctx;

/// A panel (§7.4): 1 px `line` frame, `surface` inside, square image or a hint.
pub fn draw_panel(cx: &Ctx, frame: Rect, image_rect: Rect, img: Option<&PixelImage>) {
    let t = cx.t;
    cx.c.fill(frame, t.surface);
    cx.c.frame(frame, t.line, 1);
    match img {
        Some(i) => cx.c.image(i, fit_square(i, image_rect)),
        None => {
            let inner = frame.inset_all(1);
            cx.c.text(
                crate::t!("panel.no_album_art"),
                inner,
                &cx.style(t.text_secondary).align(Align::Center),
            );
        }
    }
}

/// Keeps the aspect ratio of non-square images inside the square area.
pub fn fit_square(img: &PixelImage, r: Rect) -> Rect {
    if img.w == 0 || img.h == 0 || img.w == img.h {
        return r;
    }
    let (w, h) = if img.w > img.h {
        (r.w, (r.w as i64 * img.h as i64 / img.w as i64) as i32)
    } else {
        ((r.h as i64 * img.w as i64 / img.h as i64) as i32, r.h)
    };
    r.center_box(w, h)
}

/// Renders an Ek A abstract cover (100×100 view box) at `size` pixels.
pub fn render_cover(gfx: &Gfx, spec: &CoverSpec, size: u32, id: u64) -> Option<PixelImage> {
    if size == 0 {
        return None;
    }
    let target = gfx.bitmap_target(size, size).ok()?;
    let k = size as f32 / 100.0;
    target
        .draw(gfx, |c| {
            c.clear(spec.bg);
            let (bx, by, bw, bh, bc) = spec.band;
            let (lx, ly, lw, lh, lc) = spec.line;
            let (ccx, ccy, cr, cc) = spec.circle;
            c.shapes(
                &[Shape::Circle {
                    cx: ccx,
                    cy: ccy,
                    r: cr,
                    stroke: 0.0,
                }],
                0.0,
                0.0,
                k,
                cc,
            );
            c.shapes(
                &[Shape::Rect {
                    x: bx,
                    y: by,
                    w: bw,
                    h: bh,
                }],
                0.0,
                0.0,
                k,
                bc,
            );
            c.shapes(
                &[Shape::Rect {
                    x: lx,
                    y: ly,
                    w: lw,
                    h: lh,
                }],
                0.0,
                0.0,
                k,
                lc,
            );
        })
        .ok()?;
    let data = target.bgra().ok()?;
    Some(PixelImage {
        w: size,
        h: size,
        data,
        id,
    })
}

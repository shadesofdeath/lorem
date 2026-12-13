//! Status bar (§7.3: 22 px with a 1 px top border, padding 0 2 0 6, size grip).

use crate::geom::Rect;
use crate::sys::d2d::Align;
use crate::ui::draw::Ctx;
use crate::ui::icons;
use crate::ui::layout::StatusLayout;

pub struct StatusView<'a> {
    pub left: &'a str,
    pub right: &'a str,
    /// Progress text shown left of the right part (`text.secondary`).
    pub progress: Option<&'a str>,
    pub grip: bool,
    /// The update notice `right` starts with (§16), drawn in `accent`.
    pub notice: Option<&'a str>,
    /// The pointer is over the notice: `accent.hover`.
    pub notice_hot: bool,
}

pub fn draw(cx: &Ctx, r: Rect, l: &StatusLayout, v: &StatusView) {
    let t = cx.t;
    cx.c.fill(r, t.chrome_bg);
    cx.c.fill(l.border, t.line);
    let mut left = l.left;
    if let Some(p) = v.progress {
        let w = cx.measure(p, crate::ui::draw::W_REGULAR);
        let gap = cx.px(16);
        let pr = Rect::new(l.right.x - gap - w, l.right.y, w, l.right.h);
        if pr.x > left.x {
            cx.c.text(p, pr, &cx.style(t.text_secondary).tnum(true));
            left.w = (pr.x - gap - left.x).max(0);
        }
    }
    cx.c.text(v.left, left, &cx.style(t.text).tnum(true));
    let right = cx.style(t.text).tnum(true).align(Align::Right);
    match v.notice.filter(|n| !n.is_empty() && v.right.starts_with(n)) {
        Some(n) => {
            let len = n.encode_utf16().count() as u32;
            let c = if v.notice_hot {
                t.accent_hover
            } else {
                t.accent
            };
            cx.c.text_runs(v.right, l.right, &right, &[(0, len, c)]);
        }
        None => cx.c.text(v.right, l.right, &right),
    }
    if v.grip {
        cx.icon_at(icons::SIZE_GRIP, l.grip.x, l.grip.y, t.icon_disabled);
    }
}

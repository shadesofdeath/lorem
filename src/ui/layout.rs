//! Layout pieces shared by both layouts: window chrome (menu bar, toolbar, status bar)
//! and the toolbar / status bar internals (§7.3). Pure functions, physical pixels.

use crate::geom::{px, Rect};
use crate::ui::tools::{Kind, Tool, ToolbarConfig};

/// Design constants at 96 DPI (§7.3).
pub mod m {
    pub const MENUBAR_H: i32 = 20;
    pub const MENU_ITEM_PAD_X: i32 = 7;
    pub const MENUBAR_LEFT: i32 = 2;
    pub const TOOLBAR_CONTENT_H: i32 = 29;
    pub const TOOLBAR_PAD_LEFT: i32 = 4;
    pub const TOOLBAR_PAD_RIGHT: i32 = 6;
    pub const BUTTON_W: i32 = 24;
    pub const BUTTON_H: i32 = 22;
    pub const BUTTON_GAP: i32 = 1;
    pub const ICON: i32 = 16;
    pub const SEP_H: i32 = 20;
    pub const SEP_AFTER_BUTTONS_L: i32 = 5;
    pub const SEP_AFTER_BUTTONS_R: i32 = 6;
    pub const SEP_PAD: i32 = 8;
    pub const COMBO_W: i32 = 128;
    pub const SEEK_MIN_W: i32 = 160;
    pub const VOLUME_GAP: i32 = 4;
    pub const VOLUME_W: i32 = 96;
    pub const STATUS_CONTENT_H: i32 = 21;
    pub const STATUS_PAD_LEFT: i32 = 6;
    pub const STATUS_PAD_RIGHT: i32 = 2;
    pub const GRIP: i32 = 12;
    pub const STATUS_MIN_GAP: i32 = 16;
    pub const SPLITTER: i32 = 4;
    /// The playlist manager docked beside the playlist (Faz 40, layouts A and
    /// B): its width, which gives way first when the window is narrow.
    pub const DOCK_DEFAULT: i32 = 220;
    pub const DOCK_MIN: i32 = 160;
    pub const DOCK_MAX: i32 = 400;
    pub const TABS_H: i32 = 24;
    pub const HEADER_H: i32 = 20;
    pub const CELL_PAD: i32 = 6;
    pub const MARK_COL: i32 = 20;
}

/// Top-level bands of the main window.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Chrome {
    pub menubar: Rect,
    /// Toolbar including its 1 px bottom border.
    pub toolbar: Rect,
    pub body: Rect,
    /// Status bar including its 1 px top border (`None` when hidden).
    pub status: Option<Rect>,
}

/// One physical pixel line + scaled content (the line stays 1 px at every scale).
pub fn toolbar_height(scale: f32) -> i32 {
    px(m::TOOLBAR_CONTENT_H, scale) + 1
}

pub fn status_height(scale: f32) -> i32 {
    px(m::STATUS_CONTENT_H, scale) + 1
}

/// The toolbar's height for a content height of `content` (96 DPI; 0: the
/// toolbar is hidden): the content and its 1 px bottom line.
pub fn toolbar_height_for(content: i32, scale: f32) -> i32 {
    if content <= 0 {
        0
    } else {
        px(content, scale) + 1
    }
}

/// `toolbar`: the toolbar's content height at 96 DPI ([`m::TOOLBAR_CONTENT_H`]
/// by default, 0 when View › Toolbar is off; Faz 41).
pub fn chrome(w: i32, h: i32, scale: f32, status_visible: bool, toolbar: i32) -> Chrome {
    let mb = px(m::MENUBAR_H, scale);
    let tb = toolbar_height_for(toolbar, scale);
    let sb = if status_visible {
        status_height(scale)
    } else {
        0
    };
    let body_y = mb + tb;
    let body_h = (h - body_y - sb).max(0);
    Chrome {
        menubar: Rect::new(0, 0, w, mb),
        toolbar: Rect::new(0, mb, w, tb),
        body: Rect::new(0, body_y, w, body_h),
        status: if status_visible {
            Some(Rect::new(0, h - sb, w, sb))
        } else {
            None
        },
    }
}

/// Large toolbar buttons (Faz 41, 96 DPI): 24 px icons in 32×30 buttons,
/// separators 28 px high.
pub const BUTTON_W_LARGE: i32 = 32;
pub const BUTTON_H_LARGE: i32 = 30;
pub const ICON_LARGE: i32 = 24;
pub const SEP_H_LARGE: i32 = 28;
/// A text label starts where the button would end without it and keeps
/// this much room after it (96 DPI).
pub const LABEL_PAD: i32 = 6;

/// The toolbar's parts (Faz 41: any items in any order; the default items
/// give the §7.3 positions). An item that is not on the toolbar has an
/// empty rectangle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolbarLayout {
    /// The buttons, left to right (`Hit::Button(i)`).
    pub buttons: Vec<Rect>,
    /// The item of each button.
    pub tools: Vec<Tool>,
    /// The box each button's icon is centred in.
    pub icons: Vec<Rect>,
    /// Each button's text label (empty without labels).
    pub labels: Vec<Rect>,
    /// 24 px icons.
    pub large: bool,
    pub seps: Vec<Rect>,
    pub combo: Rect,
    /// Seekbar hit area (22 px high).
    pub seek: Rect,
    pub volume_icon: Rect,
    /// Volume slider hit area (96×22).
    pub volume: Rect,
}

/// The default toolbar inside the toolbar rectangle (border row excluded).
pub fn toolbar(r: Rect, scale: f32) -> ToolbarLayout {
    toolbar_with(r, scale, &ToolbarConfig::default(), &|_| 0)
}

/// Item `i` of `items` and its neighbours, the flexible spaces skipped.
fn real_before(items: &[Tool], i: usize) -> Option<Tool> {
    items[..i]
        .iter()
        .rev()
        .copied()
        .find(|t| t.kind() != Kind::Spacer)
}

/// The space between two items next to each other (spaces not counted):
/// 1 between buttons, 5 / 6 around a separator after buttons, 8 around the
/// other separators and between controls, 6 between a button and a control.
fn gap_between(items: &[Tool], a: usize, b: Tool, s: f32) -> i32 {
    let ka = items[a].kind();
    let v = match (ka, b.kind()) {
        (Kind::Button, Kind::Button) => m::BUTTON_GAP,
        (Kind::Button, Kind::Separator) => m::SEP_AFTER_BUTTONS_L,
        (Kind::Separator, _) => {
            if real_before(items, a).is_some_and(|t| t.kind() == Kind::Button) {
                m::SEP_AFTER_BUTTONS_R
            } else {
                m::SEP_PAD
            }
        }
        (_, Kind::Separator) => m::SEP_PAD,
        (Kind::Button, _) | (_, Kind::Button) => m::SEP_AFTER_BUTTONS_R,
        _ => m::SEP_PAD,
    };
    px(v, s)
}

/// Toolbar internals inside the toolbar rectangle (border row excluded) for
/// the items of `cfg`; `measure` gives a text label's width. Items left of
/// the seekbar are laid out from the left, those right of it from the right,
/// and the seekbar takes what is between (at least 160 px). Without a
/// seekbar the flexible spaces share the free width.
pub fn toolbar_with(
    r: Rect,
    scale: f32,
    cfg: &ToolbarConfig,
    measure: &dyn Fn(&str) -> i32,
) -> ToolbarLayout {
    let s = scale;
    let content_h = px(cfg.content_h(), s);
    let (bw, bh, sep_h) = if cfg.large {
        (
            px(BUTTON_W_LARGE, s),
            px(BUTTON_H_LARGE, s),
            px(SEP_H_LARGE, s),
        )
    } else {
        (px(m::BUTTON_W, s), px(m::BUTTON_H, s), px(m::SEP_H, s))
    };
    let ch = px(m::BUTTON_H, s);
    let by = r.y + (content_h - bh) / 2;
    let cy = r.y + (content_h - ch) / 2;
    let sep_y = r.y + (content_h - sep_h) / 2;
    let icon = px(m::ICON, s);
    let items = &cfg.items;
    let label_w = |t: Tool| {
        if cfg.labels {
            measure(t.label()) + px(LABEL_PAD, s)
        } else {
            0
        }
    };
    let width = |t: Tool| match t.kind() {
        Kind::Button => bw + label_w(t),
        Kind::Combo => px(m::COMBO_W, s),
        Kind::Volume => icon + px(m::VOLUME_GAP, s) + px(m::VOLUME_W, s),
        Kind::Separator => 1,
        Kind::Seek => px(m::SEEK_MIN_W, s),
        Kind::Spacer => 0,
    };
    let left_edge = r.x + px(m::TOOLBAR_PAD_LEFT, s);
    let right_edge = r.right() - px(m::TOOLBAR_PAD_RIGHT, s);
    // x of every item (spaces included, at their place).
    let mut xs = vec![0; items.len()];
    let mut ws: Vec<i32> = items.iter().map(|t| width(*t)).collect();
    let seek = items.iter().position(|t| t.kind() == Kind::Seek);
    let place_left = |end: usize, xs: &mut Vec<i32>, ws: &[i32]| -> Option<usize> {
        let mut x = left_edge;
        let mut prev: Option<usize> = None;
        for i in 0..end {
            if items[i].kind() == Kind::Spacer {
                xs[i] = x;
                x += ws[i];
                continue;
            }
            if let Some(p) = prev {
                x += gap_between(items, p, items[i], s);
            }
            xs[i] = x;
            x += ws[i];
            prev = Some(i);
        }
        prev
    };
    match seek {
        Some(k) => {
            for (i, t) in items.iter().enumerate() {
                if t.kind() == Kind::Spacer {
                    ws[i] = 0;
                }
            }
            let last_left = place_left(k, &mut xs, &ws);
            let seek_x = match last_left {
                Some(p) => xs[p] + ws[p] + gap_between(items, p, items[k], s),
                None => left_edge,
            };
            // From the right edge back to the seekbar.
            let mut right = right_edge;
            let mut next: Option<usize> = None;
            for i in (k + 1..items.len()).rev() {
                if items[i].kind() == Kind::Spacer {
                    xs[i] = right;
                    continue;
                }
                if let Some(n) = next {
                    right -= gap_between(items, i, items[n], s);
                }
                xs[i] = right - ws[i];
                right = xs[i];
                next = Some(i);
            }
            let seek_right = match next {
                Some(n) => right - gap_between(items, k, items[n], s),
                None => right_edge,
            };
            xs[k] = seek_x;
            ws[k] = (seek_right - seek_x).max(px(m::SEEK_MIN_W, s));
        }
        None => {
            // Fixed widths and gaps first; the spaces share the rest.
            let spaces = items.iter().filter(|t| t.kind() == Kind::Spacer).count() as i32;
            let mut used = 0;
            let mut prev: Option<usize> = None;
            for (i, t) in items.iter().enumerate() {
                if t.kind() == Kind::Spacer {
                    continue;
                }
                if let Some(p) = prev {
                    used += gap_between(items, p, *t, s);
                }
                used += ws[i];
                prev = Some(i);
            }
            let free = (right_edge - left_edge - used).max(0);
            if spaces > 0 {
                let mut extra = free % spaces;
                for (i, t) in items.iter().enumerate() {
                    if t.kind() == Kind::Spacer {
                        ws[i] = free / spaces + i32::from(extra > 0);
                        extra -= 1;
                    }
                }
            }
            place_left(items.len(), &mut xs, &ws);
        }
    }
    let mut l = ToolbarLayout {
        large: cfg.large,
        ..Default::default()
    };
    for (i, t) in items.iter().enumerate() {
        let (x, w) = (xs[i], ws[i]);
        match t.kind() {
            Kind::Button => {
                let b = Rect::new(x, by, w, bh);
                l.buttons.push(b);
                l.tools.push(*t);
                l.icons.push(Rect::new(x, by, bw, bh));
                l.labels.push(if cfg.labels {
                    Rect::new(x + bw, by, (w - bw - px(LABEL_PAD, s)).max(0), bh)
                } else {
                    Rect::default()
                });
            }
            Kind::Combo => l.combo = Rect::new(x, cy, w, ch),
            Kind::Seek => l.seek = Rect::new(x, cy, w, ch),
            Kind::Volume => {
                l.volume_icon = Rect::new(x, r.y + (content_h - icon) / 2, icon, icon);
                let vx = x + icon + px(m::VOLUME_GAP, s);
                l.volume = Rect::new(vx, cy, px(m::VOLUME_W, s), ch);
            }
            Kind::Separator => l.seps.push(Rect::new(x, sep_y, 1, sep_h)),
            Kind::Spacer => {}
        }
    }
    l
}

/// Slider geometry inside its 22 px hit area (§7.3 seekbar).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct SliderParts {
    pub track: Rect,
    /// An 8×18 bar centred on the value (the classic thumb; hit tests and
    /// tooltips use its centre).
    pub thumb: Rect,
    /// Fill from the track start to the thumb centre.
    pub fill: Rect,
    /// The round thumb's square: [`SLIDER_THUMB`] px across, centred on the
    /// track at the value (Faz 18).
    pub knob: Rect,
}

/// Diameter of the round slider thumb (96 DPI). It travels inside the hit
/// area, so its centre spans the hit width minus one diameter.
pub const SLIDER_THUMB: i32 = 18;

/// `frac` in 0..=1; the round thumb travels so that it stays inside the hit
/// area, and the fill ends at its centre.
pub fn slider_parts(hit: Rect, frac: f32, scale: f32) -> SliderParts {
    let track_h = px(4, scale);
    let track_y = hit.y + px(9, scale);
    let d = px(SLIDER_THUMB, scale);
    let travel = (hit.w - d).max(0);
    let f = frac.clamp(0.0, 1.0);
    let center = hit.x + d / 2 + ((travel as f32) * f).round() as i32;
    let bar_w = px(8, scale);
    let bar_h = px(18, scale);
    let track_mid = track_y + track_h / 2;
    SliderParts {
        track: Rect::new(hit.x, track_y, hit.w, track_h),
        thumb: Rect::new(center - bar_w / 2, hit.y + px(2, scale), bar_w, bar_h),
        fill: Rect::new(hit.x, track_y, (center - hit.x).max(0), track_h),
        knob: Rect::new(center - d / 2, track_mid - d / 2, d, d),
    }
}

/// Fraction for a mouse x inside a slider hit area (the inverse of
/// [`slider_parts`]: a press puts the thumb's centre under the pointer).
pub fn slider_frac_at(hit: Rect, x: i32, scale: f32) -> f32 {
    let d = px(SLIDER_THUMB, scale);
    let travel = (hit.w - d).max(1);
    ((x - hit.x - d / 2) as f32 / travel as f32).clamp(0.0, 1.0)
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusLayout {
    /// The 1 px top border row.
    pub border: Rect,
    pub left: Rect,
    pub right: Rect,
    pub grip: Rect,
    /// The update notice at the start of the right part (§16; empty without one).
    pub notice: Rect,
}

/// Status bar internals. `right_w` is the measured width of the right text,
/// `notice_w` that of the update notice it starts with (0 without one).
pub fn status(r: Rect, scale: f32, right_w: i32, notice_w: i32) -> StatusLayout {
    let border = Rect::new(r.x, r.y, r.w, 1);
    let content = Rect::new(r.x, r.y + 1, r.w, r.h - 1);
    let grip_sz = px(m::GRIP, scale);
    let grip = Rect::new(
        r.right() - px(m::STATUS_PAD_RIGHT, scale) - grip_sz,
        r.bottom() - grip_sz,
        grip_sz,
        grip_sz,
    );
    let right_end = grip.x - px(m::CELL_PAD, scale);
    let right = Rect::new(right_end - right_w, content.y, right_w, content.h);
    let left_x = content.x + px(m::STATUS_PAD_LEFT, scale);
    let left_end = right.x - px(m::STATUS_MIN_GAP, scale);
    let left = Rect::new(left_x, content.y, (left_end - left_x).max(0), content.h);
    let notice = if notice_w > 0 {
        Rect::new(right.x, content.y, notice_w.min(right_w), content.h)
    } else {
        Rect::default()
    };
    StatusLayout {
        border,
        left,
        right,
        grip,
        notice,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_default_size() {
        let c = chrome(1280, 769, 1.0, true, m::TOOLBAR_CONTENT_H);
        assert_eq!(c.menubar, Rect::new(0, 0, 1280, 20));
        assert_eq!(c.toolbar, Rect::new(0, 20, 1280, 30));
        assert_eq!(c.body, Rect::new(0, 50, 1280, 697));
        assert_eq!(c.status, Some(Rect::new(0, 747, 1280, 22)));
        // Faz 41: hidden, the body starts under the menu bar.
        let c = chrome(1280, 769, 1.0, true, 0);
        assert_eq!(c.toolbar, Rect::new(0, 20, 1280, 0));
        assert_eq!(c.body, Rect::new(0, 20, 1280, 727));
        assert_eq!(chrome(1280, 769, 1.5, false, 37).toolbar.h, 57);
    }

    #[test]
    fn toolbar_positions() {
        let t = toolbar(Rect::new(0, 20, 1280, 30), 1.0);
        assert_eq!(t.buttons[0], Rect::new(4, 23, 24, 22));
        assert_eq!(t.buttons[5], Rect::new(129, 23, 24, 22));
        assert_eq!(t.seps[0], Rect::new(158, 24, 1, 20));
        assert_eq!(t.combo, Rect::new(165, 23, 128, 22));
        assert_eq!(t.seps[1].x, 301);
        assert_eq!(t.seek.x, 310);
        assert_eq!(t.volume, Rect::new(1178, 23, 96, 22));
        assert_eq!(t.volume_icon.x, 1158);
        assert_eq!(t.seps[2].x, 1149);
        assert_eq!(t.seek.right(), 1141);
        // The default configuration is the same layout (Faz 41).
        let d = toolbar_with(
            Rect::new(0, 20, 1280, 30),
            1.0,
            &ToolbarConfig::default(),
            &|t| t.len() as i32 * 100,
        );
        assert_eq!(d.buttons, t.buttons);
        assert_eq!(d.seps, t.seps);
        assert_eq!((d.combo, d.seek, d.volume), (t.combo, t.seek, t.volume));
        assert_eq!(d.tools, &DEFAULT_ITEMS_BUTTONS);
        assert!(d.labels.iter().all(|r| r.is_empty()));
    }

    const DEFAULT_ITEMS_BUTTONS: [Tool; 6] = [
        Tool::Stop,
        Tool::Play,
        Tool::Pause,
        Tool::Previous,
        Tool::Next,
        Tool::Random,
    ];

    fn custom(items: &[Tool], large: bool, labels: bool, w: i32, s: f32) -> ToolbarLayout {
        let cfg = ToolbarConfig {
            items: items.to_vec(),
            large,
            labels,
        };
        let h = px(cfg.content_h(), s);
        // A label is 7 px per character.
        toolbar_with(Rect::new(0, 20, w, h), s, &cfg, &|t| {
            (t.chars().count() as f32 * 7.0 * s) as i32
        })
    }

    /// Faz 41: without a seekbar the flexible spaces share the free width;
    /// separators keep their gaps.
    #[test]
    fn toolbar_without_seekbar_spreads_the_spaces() {
        let t = custom(
            &[
                Tool::Play,
                Tool::Spacer,
                Tool::Mute,
                Tool::Separator,
                Tool::Spacer,
                Tool::Volume,
            ],
            false,
            false,
            1000,
            1.0,
        );
        assert_eq!(t.tools, [Tool::Play, Tool::Mute]);
        assert_eq!(t.seek, Rect::default());
        assert_eq!(t.combo, Rect::default());
        assert_eq!(t.volume.right(), 1000 - 6);
        assert_eq!(t.buttons[0], Rect::new(4, 23, 24, 22));
        // Fixed: 24 + 1 + 24 + 5 (button → separator) + 1 + 6 (separator
        // → volume) + 16 + 4 + 96 = 177 of 990; the two spaces share 813.
        assert_eq!(t.buttons[1].x, 4 + 24 + 407 + 1);
        assert_eq!(t.seps[0].x, t.buttons[1].right() + 5);
        assert_eq!(t.volume_icon.x, t.seps[0].right() + 406 + 6);
        // The remainder goes to the first spaces.
        let u = custom(
            &[Tool::Spacer, Tool::Play, Tool::Spacer],
            false,
            false,
            37,
            1.0,
        );
        assert_eq!(u.buttons[0].x, 4 + 2);
        // Nothing fits: the spaces get nothing, the items stay in order.
        let v = custom(
            &[Tool::Play, Tool::Spacer, Tool::Volume],
            false,
            false,
            60,
            1.0,
        );
        assert!(v.volume_icon.x > v.buttons[0].right());
    }

    /// Faz 41: separators between buttons, after a control, two in a row.
    #[test]
    fn toolbar_separators_keep_the_default_gaps() {
        let t = custom(
            &[
                Tool::Stop,
                Tool::Separator,
                Tool::Separator,
                Tool::Play,
                Tool::Order,
                Tool::Separator,
                Tool::Seekbar,
            ],
            false,
            false,
            800,
            1.0,
        );
        assert_eq!(t.seps.len(), 3);
        assert_eq!(t.seps[0].x, t.buttons[0].right() + 5);
        assert_eq!(t.seps[1].x, t.seps[0].right() + 6);
        assert_eq!(t.buttons[1].x, t.seps[1].right() + 8);
        assert_eq!(t.combo.x, t.buttons[1].right() + 6);
        assert_eq!(t.seps[2].x, t.combo.right() + 8);
        assert_eq!(t.seek.x, t.seps[2].right() + 8);
        assert_eq!(t.seek.right(), 800 - 6);
        // Spaces next to a seekbar take nothing.
        let u = custom(
            &[Tool::Play, Tool::Spacer, Tool::Seekbar],
            false,
            false,
            800,
            1.0,
        );
        assert_eq!(u.seek.x, u.buttons[0].right() + 6);
    }

    /// Faz 41: large icons (32×30 buttons, a 37 px toolbar) and labels
    /// right of the icons, at 1.0 and 1.5.
    #[test]
    fn toolbar_large_icons_and_labels() {
        let t = custom(
            &[Tool::Play, Tool::Seekbar, Tool::Mute],
            true,
            false,
            800,
            1.0,
        );
        assert_eq!(t.buttons[0], Rect::new(4, 23, 32, 30));
        assert!(t.large);
        assert_eq!(t.seek, Rect::new(4 + 32 + 6, 27, 800 - 6 - 32 - 6 - 42, 22));
        assert_eq!(t.buttons[1].right(), 800 - 6);
        let l = custom(
            &[Tool::Play, Tool::Mute, Tool::Seekbar],
            false,
            true,
            800,
            1.0,
        );
        // "Play" is 28 px, "Mute" 28 px: 24 + 28 + 6 each.
        assert_eq!(l.buttons[0], Rect::new(4, 23, 58, 22));
        assert_eq!(l.labels[0], Rect::new(28, 23, 28, 22));
        assert_eq!(l.icons[0], Rect::new(4, 23, 24, 22));
        assert_eq!(l.buttons[1].x, 4 + 58 + 1);
        assert_eq!(l.seek.x, l.buttons[1].right() + 6);
        // At 1.5 everything scales.
        let b = custom(
            &[Tool::Play, Tool::Seekbar, Tool::Mute],
            true,
            true,
            1200,
            1.5,
        );
        assert_eq!(b.buttons[0].x, 6);
        assert_eq!(b.buttons[0].h, 45);
        assert_eq!(b.icons[0].w, 48);
        assert_eq!(b.labels[0].x, 6 + 48);
        assert_eq!(b.labels[0].w, 42);
        assert_eq!(b.seek.h, 33);
        assert_eq!(b.buttons[1].right(), 1200 - 9);
        let d = toolbar(Rect::new(0, 30, 1920, 44), 1.5);
        assert_eq!(d.buttons[0], Rect::new(6, 35, 36, 33));
    }

    #[test]
    fn status_notice_starts_the_right_part() {
        let r = Rect::new(0, 747, 1280, 22);
        let plain = status(r, 1.0, 120, 0);
        assert_eq!(plain.notice, Rect::default());
        assert_eq!(plain.grip, Rect::new(1266, 757, 12, 12));
        assert_eq!(plain.right, Rect::new(1140, 748, 120, 21));
        assert_eq!(plain.left.right(), plain.right.x - 16);

        let with = status(r, 1.0, 270, 140);
        assert_eq!(with.right, Rect::new(990, 748, 270, 21));
        assert_eq!(with.notice, Rect::new(990, 748, 140, 21));
        assert_eq!(with.left.right(), with.notice.x - 16);
        // Never wider than the right part.
        assert_eq!(status(r, 1.0, 50, 80).notice.w, 50);
    }

    #[test]
    fn slider_fill_ends_at_thumb_centre() {
        let hit = Rect::new(100, 0, 200, 22);
        let p = slider_parts(hit, 0.5, 1.0);
        assert_eq!(p.track, Rect::new(100, 9, 200, 4));
        // The 18 px thumb travels over 182 px: centre at 100 + 9 + 91.
        assert_eq!(p.knob, Rect::new(191, 2, 18, 18));
        assert_eq!(p.fill.right(), 200);
        assert_eq!(p.thumb, Rect::new(196, 2, 8, 18));
        assert_eq!(p.fill.right(), p.thumb.x + p.thumb.w / 2);
        // The thumb stays inside the hit area at both ends.
        let z = slider_parts(hit, 0.0, 1.0);
        assert_eq!(z.knob.x, 100);
        assert_eq!(slider_parts(hit, 1.0, 1.0).knob.right(), 300);
        // A press at the thumb's centre keeps the value.
        for f in [0.0, 0.25, 0.5, 1.0] {
            let c = slider_parts(hit, f, 1.0).fill.right();
            assert!((slider_frac_at(hit, c, 1.0) - f).abs() < 0.01, "{f}");
        }
        for s in [1.25f32, 1.5, 2.0] {
            let hit = Rect::new(100, 0, px(200, s), px(22, s));
            let p = slider_parts(hit, 1.0, s);
            assert!(p.knob.right() <= hit.right() && p.knob.y >= 0, "{s}");
            assert!(p.knob.bottom() <= hit.bottom(), "{s}");
        }
    }
}

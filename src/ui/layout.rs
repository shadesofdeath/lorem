//! Layout pieces shared by both layouts: window chrome (menu bar, toolbar, status bar)
//! and the toolbar / status bar internals (§7.3). Pure functions, physical pixels.

use crate::geom::{px, Rect};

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

pub fn chrome(w: i32, h: i32, scale: f32, status_visible: bool) -> Chrome {
    let mb = px(m::MENUBAR_H, scale);
    let tb = toolbar_height(scale);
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

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolbarLayout {
    /// Stop, Play, Pause, Previous, Next, Random.
    pub buttons: [Rect; 6],
    pub sep1: Rect,
    pub combo: Rect,
    pub sep2: Rect,
    /// Seekbar hit area (22 px high).
    pub seek: Rect,
    pub sep3: Rect,
    pub volume_icon: Rect,
    /// Volume slider hit area (96×22).
    pub volume: Rect,
}

/// Toolbar internals inside the toolbar rectangle (border row excluded).
pub fn toolbar(r: Rect, scale: f32) -> ToolbarLayout {
    let content_h = px(m::TOOLBAR_CONTENT_H, scale);
    let bw = px(m::BUTTON_W, scale);
    let bh = px(m::BUTTON_H, scale);
    let gap = px(m::BUTTON_GAP, scale);
    let by = r.y + (content_h - bh) / 2;
    let sep_h = px(m::SEP_H, scale);
    let sep_y = r.y + (content_h - sep_h) / 2;
    let mut x = r.x + px(m::TOOLBAR_PAD_LEFT, scale);
    let mut buttons = [Rect::ZERO; 6];
    for (i, b) in buttons.iter_mut().enumerate() {
        if i > 0 {
            x += gap;
        }
        *b = Rect::new(x, by, bw, bh);
        x += bw;
    }
    x += px(m::SEP_AFTER_BUTTONS_L, scale);
    let sep1 = Rect::new(x, sep_y, 1, sep_h);
    x += 1 + px(m::SEP_AFTER_BUTTONS_R, scale);
    let combo = Rect::new(x, by, px(m::COMBO_W, scale), bh);
    x += combo.w + px(m::SEP_PAD, scale);
    let sep2 = Rect::new(x, sep_y, 1, sep_h);
    x += 1 + px(m::SEP_PAD, scale);
    let seek_x = x;
    // Right side, laid out from the right edge.
    let right = r.right() - px(m::TOOLBAR_PAD_RIGHT, scale);
    let vol_w = px(m::VOLUME_W, scale);
    let volume = Rect::new(right - vol_w, by, vol_w, bh);
    let icon = px(m::ICON, scale);
    let volume_icon = Rect::new(
        volume.x - px(m::VOLUME_GAP, scale) - icon,
        r.y + (content_h - icon) / 2,
        icon,
        icon,
    );
    let sep3_x = volume_icon.x - px(m::SEP_PAD, scale) - 1;
    let sep3 = Rect::new(sep3_x, sep_y, 1, sep_h);
    let seek_right = sep3_x - px(m::SEP_PAD, scale);
    let seek_w = (seek_right - seek_x).max(px(m::SEEK_MIN_W, scale));
    let seek = Rect::new(seek_x, by, seek_w, bh);
    ToolbarLayout {
        buttons,
        sep1,
        combo,
        sep2,
        seek,
        sep3,
        volume_icon,
        volume,
    }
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
        let c = chrome(1280, 769, 1.0, true);
        assert_eq!(c.menubar, Rect::new(0, 0, 1280, 20));
        assert_eq!(c.toolbar, Rect::new(0, 20, 1280, 30));
        assert_eq!(c.body, Rect::new(0, 50, 1280, 697));
        assert_eq!(c.status, Some(Rect::new(0, 747, 1280, 22)));
    }

    #[test]
    fn toolbar_positions() {
        let t = toolbar(Rect::new(0, 20, 1280, 30), 1.0);
        assert_eq!(t.buttons[0], Rect::new(4, 23, 24, 22));
        assert_eq!(t.buttons[5], Rect::new(129, 23, 24, 22));
        assert_eq!(t.sep1, Rect::new(158, 24, 1, 20));
        assert_eq!(t.combo, Rect::new(165, 23, 128, 22));
        assert_eq!(t.sep2.x, 301);
        assert_eq!(t.seek.x, 310);
        assert_eq!(t.volume, Rect::new(1178, 23, 96, 22));
        assert_eq!(t.volume_icon.x, 1158);
        assert_eq!(t.sep3.x, 1149);
        assert_eq!(t.seek.right(), 1141);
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

//! Toolbar (§6.2, §7.3, §7.6): transport buttons, order combo, seekbar, volume.

use crate::geom::Rect;
use crate::ui::draw::Ctx;
use crate::ui::hit::{Button, BUTTONS};
use crate::ui::icons;
use crate::ui::layout::ToolbarLayout;
pub use crate::ui::widgets::controls::ThumbState;
use crate::ui::widgets::controls::{self, ComboLook, SliderLook};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum BtnState {
    #[default]
    Normal,
    Hover,
    Pressed,
    Disabled,
}

pub struct ToolbarView<'a> {
    pub buttons: [BtnState; 6],
    /// Button with keyboard focus (1 px `accent` ring 2 px inside).
    pub focused_button: Option<usize>,
    pub combo_text: &'a str,
    pub combo_hover: bool,
    pub combo_open: bool,
    /// Keyboard focus on the combo: `accent` border (§7.6).
    pub combo_focus: bool,
    pub seek_frac: f32,
    pub seek: ThumbState,
    pub volume_frac: f32,
    pub volume: ThumbState,
}

fn icon_for(b: Button) -> &'static [crate::sys::d2d::Shape] {
    match b {
        Button::Stop => icons::STOP,
        Button::Play => icons::PLAY,
        Button::Pause => icons::PAUSE,
        Button::Previous => icons::PREVIOUS,
        Button::Next => icons::NEXT,
        Button::Random => icons::RANDOM,
    }
}

/// The volume glyph for a slider position: muted at zero, one wave up to
/// half way (−12 dB), two waves above.
pub fn volume_icon(frac: f32) -> &'static [crate::sys::d2d::Shape] {
    if frac <= 0.0 {
        icons::VOLUME_MUTE
    } else if frac < 0.5 {
        icons::VOLUME_LOW
    } else {
        icons::VOLUME
    }
}

pub fn draw(cx: &Ctx, bar: Rect, l: &ToolbarLayout, v: &ToolbarView) {
    let t = cx.t;
    cx.c.fill(bar, t.chrome_bg);
    // 1 px bottom border, always one physical pixel.
    cx.c.hline(bar.x, bar.bottom() - 1, bar.w, t.line);
    let rad = cx.radius();
    for (i, (r, b)) in l.buttons.iter().zip(BUTTONS.iter()).enumerate() {
        let st = v.buttons.get(i).copied().unwrap_or_default();
        let (bg, ic) = match st {
            BtnState::Normal => (None, t.icon),
            BtnState::Hover => (Some((t.hover_chrome, t.hover_chrome_border)), t.icon),
            BtnState::Pressed => (Some((t.pressed, t.pressed_border)), t.icon),
            BtnState::Disabled => (None, t.icon_disabled),
        };
        if let Some((fill, border)) = bg {
            cx.round_box(*r, rad, fill, border);
        }
        cx.icon(icon_for(*b), *r, ic);
        if v.focused_button == Some(i) {
            let inset = cx.px(2);
            controls::draw_focus_ring(cx, r.inset_all(inset), rad - inset as f32);
        }
    }
    for s in [l.sep1, l.sep2, l.sep3] {
        cx.c.fill(s, t.line_toolbar);
    }
    draw_combo(
        cx,
        l.combo,
        v.combo_text,
        v.combo_hover,
        v.combo_open,
        v.combo_focus,
    );
    draw_slider(cx, l.seek, v.seek_frac, v.seek);
    cx.icon(volume_icon(v.volume_frac), l.volume_icon, t.icon);
    draw_slider(cx, l.volume, v.volume_frac, v.volume);
}

/// Combo box (§7.3: text inset 6, arrow 16×16 at right 3 / top 3, 1 px border).
pub fn draw_combo(cx: &Ctx, r: Rect, text: &str, hover: bool, open: bool, focus: bool) {
    let look = ComboLook {
        hover,
        open,
        focused: focus,
        disabled: false,
    };
    controls::draw_combo(cx, r, text, look);
}

/// Seek / volume slider inside its 22 px hit area (§7.3). Disabled (the
/// seekbar while stopped or on a stream): the track alone, no fill, no thumb.
pub fn draw_slider(cx: &Ctx, hit: Rect, frac: f32, st: ThumbState) {
    let look = SliderLook {
        thumb: st,
        focused: false,
        hide_disabled_thumb: true,
    };
    controls::draw_slider(cx, hit, frac, look);
}

#[cfg(test)]
mod tests {
    use crate::i18n::{text_in, Lang};
    use crate::sys::com::ComGuard;
    use crate::sys::d2d::Gfx;
    use crate::ui::draw::{font, W_REGULAR};
    use crate::ui::layout::m;

    /// The playback order names (as Playback › Order words them) fit in the
    /// fixed width order combo in both languages (§18); a longer text would be
    /// cut with "…" by the text layout.
    #[test]
    fn order_names_fit_the_combo() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        // `controls::draw_combo`: text inset 6, the 16 px arrow 3 from the right.
        let room = (m::COMBO_W - 6 - 16 - 3) as f32;
        for lang in [Lang::En, Lang::Tr] {
            for key in [
                "menu.playback.order_default",
                "menu.playback.order_repeat_playlist",
                "menu.playback.order_repeat_track",
                "menu.playback.order_shuffle",
            ] {
                let text = crate::ui::menu::parse_label(text_in(lang, key)).0;
                let w = gfx.measure(&text, font(1.0, W_REGULAR));
                assert!(w <= room, "{lang:?} {text}: {w} > {room}");
            }
        }
    }
}

//! Toolbar (§6.2, §7.3, §7.6): transport buttons, order combo, seekbar, volume.
//! With the playing track's waveform (Faz 25) the seekbar shows it instead of
//! the slider track: a still picture, redrawn only as the position moves.

use crate::audio::waveform::{amplitude, Waveform};
use crate::geom::Rect;
use crate::ui::draw::Ctx;
use crate::ui::hit::{Button, BUTTONS};
use crate::ui::icons;
use crate::ui::layout::{ToolbarLayout, SLIDER_THUMB};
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
    /// The playing track's waveform (View › Waveform seekbar).
    pub waveform: Option<&'a Waveform>,
    /// Chapter starts as fractions of the track (Faz 24).
    pub chapters: &'a [f32],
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
    match v.waveform {
        Some(w) if v.seek != ThumbState::Disabled && !w.is_empty() => {
            draw_waveform(cx, l.seek, w, v.seek_frac, v.seek);
            draw_chapter_gaps(cx, l.seek, v.chapters, None);
        }
        _ => {
            draw_slider(cx, l.seek, v.seek_frac, v.seek);
            if v.seek != ThumbState::Disabled {
                let parts = crate::ui::layout::slider_parts(l.seek, v.seek_frac, cx.s);
                draw_chapter_gaps(cx, l.seek, v.chapters, Some(parts));
            }
        }
    }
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

/// Bar width and gap of the waveform seekbar (96 DPI).
const WAVE_BAR: i32 = 2;
const WAVE_GAP: i32 = 1;

/// The waveform seekbar (Faz 25) in the seek hit area: one bar per 3 px,
/// mirrored around the middle — the peak light, the RMS strong — across the
/// thumb's travel (so a click lands where [`crate::ui::layout::slider_frac_at`]
/// puts it). Heights follow the square root of the amplitude: loud masters do
/// not fill the bar, quiet passages stay visible. Bars left of the position
/// take the accent colour; while hovered or dragged a line marks the position.
pub fn draw_waveform(cx: &Ctx, hit: Rect, w: &Waveform, frac: f32, st: ThumbState) {
    let t = cx.t;
    let d = cx.px(SLIDER_THUMB);
    let x0 = hit.x + d / 2;
    let width = hit.w - d;
    if width <= 0 {
        return;
    }
    let bar = cx.px(WAVE_BAR).max(1);
    let step = bar + cx.px(WAVE_GAP).max(1);
    let n = (width / step).max(1) as usize;
    let cols = w.columns(n);
    let mid = hit.y + hit.h / 2;
    let half = (hit.h / 2 - cx.px(1)).max(1);
    let head = x0 + (width as f32 * frac.clamp(0.0, 1.0)).round() as i32;
    let played = (t.accent.mix(t.chrome_bg, 0.45), t.accent);
    let ahead = (
        t.text_secondary.mix(t.chrome_bg, 0.32),
        t.text_secondary.mix(t.chrome_bg, 0.7),
    );
    for (i, c) in cols.iter().enumerate() {
        let x = x0 + i as i32 * step;
        let (peak_color, rms_color) = if x + bar / 2 < head { played } else { ahead };
        // Silence still shows a 2 px line, so the bar keeps its shape.
        let height = |level: u8| amplitude(level).clamp(0.0, 1.0).sqrt() * half as f32;
        let ph = (height(c.peak).round() as i32).max(1);
        let rh = (height(c.rms).round() as i32).min(ph);
        cx.c.fill(Rect::new(x, mid - ph, bar, 2 * ph), peak_color);
        if rh > 0 {
            cx.c.fill(Rect::new(x, mid - rh, bar, 2 * rh), rms_color);
        }
    }
    if matches!(st, ThumbState::Hover | ThumbState::Drag) {
        let lw = cx.px(2).max(1);
        cx.c.fill(Rect::new(head - lw / 2, hit.y, lw, hit.h), t.text);
    }
}

/// Chapter starts (fractions of the track) as 2 px gaps in the seekbar
/// (Faz 24): through the slider track (`slider`: its parts; not under the
/// thumb), or through the waveform's bars. Positions follow the thumb's
/// travel, like clicks.
pub fn draw_chapter_gaps(
    cx: &Ctx,
    hit: Rect,
    chapters: &[f32],
    slider: Option<crate::ui::layout::SliderParts>,
) {
    if chapters.is_empty() {
        return;
    }
    let d = cx.px(SLIDER_THUMB);
    let travel = (hit.w - d).max(0);
    let g = cx.px(2).max(1);
    for &f in chapters {
        let x = hit.x + d / 2 + (travel as f32 * f.clamp(0.0, 1.0)).round() as i32;
        let gap = match slider {
            Some(p) if x + g > p.knob.x && x - g < p.knob.right() => continue,
            Some(p) => Rect::new(x - g / 2, p.track.y, g, p.track.h),
            None => Rect::new(x - g / 2, hit.y, g, hit.h),
        };
        cx.c.fill(gap, cx.t.chrome_bg);
    }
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

    /// The waveform seekbar (Faz 25): one 2 px bar every 3 px across the
    /// thumb's travel, the played part in the accent colour (the RMS core
    /// solid, the peak lighter), the rest grey; silence keeps a 2 px line.
    #[test]
    fn waveform_seekbar_colours_the_played_part() {
        use super::{draw_waveform, ThumbState};
        use crate::audio::waveform::{level, Column, Waveform};
        use crate::geom::Rect;
        use crate::ui::draw::Ctx;
        use crate::ui::tokens::Tokens;
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let t = Tokens::light();
        let draw = |w: &Waveform, frac: f32, st: ThumbState| {
            // 318 px: 300 px of travel after the 18 px thumb, 100 bars from x 9.
            let (wd, ht) = (318u32, 22u32);
            let target = gfx.bitmap_target(wd, ht).expect("target");
            target
                .draw(&gfx, |c| {
                    c.clear(t.chrome_bg);
                    let cx = Ctx::new(c, &t, 1.0);
                    let hit = Rect::new(0, 0, wd as i32, ht as i32);
                    draw_waveform(&cx, hit, w, frac, st);
                })
                .expect("draw");
            let px = target.pixels().expect("pixels");
            move |x: u32, y: u32| px[(y * wd + x) as usize] & 0xFF_FFFF
        };
        let loud = Column {
            peak: level(1.0),
            rms: level(0.5),
        };
        let at = draw(
            &Waveform::new(vec![loud; 64], 60_000),
            0.5,
            ThumbState::Normal,
        );
        let bg = t.chrome_bg.to_rgb();
        // Bar 0 (x 9–10) is played: the RMS core on the middle row, the peak
        // near the top; x 11 is the gap; bar 90 (x 279) is still ahead.
        assert_eq!(at(9, 11), t.accent.to_rgb());
        assert_eq!(at(10, 2), t.accent.mix(t.chrome_bg, 0.45).to_rgb());
        assert_eq!(at(11, 11), bg);
        assert_eq!(at(8, 11), bg);
        assert_eq!(at(279, 11), t.text_secondary.mix(t.chrome_bg, 0.7).to_rgb());
        // The head (x 159) only gets a line while hovered or dragged.
        assert_eq!(at(158, 0), bg);
        let hover = draw(
            &Waveform::new(vec![loud; 64], 60_000),
            0.5,
            ThumbState::Hover,
        );
        assert_eq!(hover(159, 0), t.text.to_rgb());
        // A silent track: 2 px lines on the middle rows only.
        let quiet = Column { peak: 0, rms: 0 };
        let at = draw(
            &Waveform::new(vec![quiet; 64], 60_000),
            0.0,
            ThumbState::Normal,
        );
        let line = t.text_secondary.mix(t.chrome_bg, 0.32).to_rgb();
        assert_eq!((at(9, 10), at(9, 11)), (line, line));
        assert_eq!((at(9, 9), at(9, 12)), (bg, bg));
    }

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
                "menu.playback.order_smart_shuffle",
            ] {
                let text = crate::ui::menu::parse_label(text_in(lang, key)).0;
                let w = gfx.measure(&text, font(1.0, W_REGULAR));
                assert!(w <= room, "{lang:?} {text}: {w} > {room}");
            }
        }
    }
}

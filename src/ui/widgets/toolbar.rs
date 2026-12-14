//! Toolbar (§6.2, §7.3, §7.6): transport buttons, order combo, seekbar, volume;
//! since Faz 41 any items of [`crate::ui::tools`], with large icons and text
//! labels on request.
//! With the playing track's waveform (Faz 25) the seekbar shows it instead of
//! the slider track: a still picture, redrawn only as the position moves.

use crate::audio::waveform::{amplitude, Waveform};
use crate::geom::Rect;
use crate::ui::draw::Ctx;
use crate::ui::icons;
use crate::ui::layout::{ToolbarLayout, ICON_LARGE, SLIDER_THUMB};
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
    /// One per button of the layout.
    pub buttons: Vec<BtnState>,
    /// Buttons whose setting is on (Mute, Stop after current, …): drawn
    /// pressed.
    pub checked: Vec<bool>,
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
    /// A-B loop (Faz 43): A and B (`None` while only A is set) as fractions
    /// of the track.
    pub ab: Option<(f32, Option<f32>)>,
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
    for (i, (r, tool)) in l.buttons.iter().zip(l.tools.iter()).enumerate() {
        let st = v.buttons.get(i).copied().unwrap_or_default();
        let checked = v.checked.get(i).copied().unwrap_or(false);
        let pressed = (t.pressed, t.pressed_border);
        let (bg, ic) = match st {
            BtnState::Normal => (checked.then_some(pressed), t.icon),
            BtnState::Hover if checked => (Some(pressed), t.icon),
            BtnState::Hover => (Some((t.hover_chrome, t.hover_chrome_border)), t.icon),
            BtnState::Pressed => (Some(pressed), t.icon),
            BtnState::Disabled => (None, t.icon_disabled),
        };
        if let Some((fill, border)) = bg {
            cx.round_box(*r, rad, fill, border);
        }
        let ir = l.icons.get(i).copied().unwrap_or(*r);
        if l.large {
            let size = cx.px(ICON_LARGE);
            let x = ir.x + (ir.w - size) / 2;
            let y = ir.y + (ir.h - size) / 2;
            let scale = size as f32 / 16.0;
            cx.c.shapes(tool.icon(), x as f32, y as f32, scale, ic);
        } else {
            cx.icon(tool.icon(), ir, ic);
        }
        if let Some(lr) = l.labels.get(i).filter(|lr| lr.w > 0) {
            let color = if st == BtnState::Disabled {
                t.text_disabled
            } else {
                t.text
            };
            cx.text(tool.label(), *lr, color);
        }
        if v.focused_button == Some(i) {
            let inset = cx.px(2);
            controls::draw_focus_ring(cx, r.inset_all(inset), rad - inset as f32);
        }
    }
    for s in &l.seps {
        cx.c.fill(*s, t.line_toolbar);
    }
    if l.combo.w > 0 {
        draw_combo(
            cx,
            l.combo,
            v.combo_text,
            v.combo_hover,
            v.combo_open,
            v.combo_focus,
        );
    }
    if l.seek.w > 0 {
        draw_seek(cx, l, v);
    }
    if l.volume.w > 0 {
        cx.icon(volume_icon(v.volume_frac), l.volume_icon, t.icon);
        draw_slider(cx, l.volume, v.volume_frac, v.volume);
    }
}

/// The seekbar: the waveform or the slider, chapter gaps and the A-B loop.
fn draw_seek(cx: &Ctx, l: &ToolbarLayout, v: &ToolbarView) {
    let ab = v.ab.filter(|_| v.seek != ThumbState::Disabled);
    match v.waveform {
        Some(w) if v.seek != ThumbState::Disabled && !w.is_empty() => {
            if let Some((a, Some(b))) = ab {
                draw_ab_band(cx, l.seek, a, b);
            }
            draw_waveform(cx, l.seek, w, v.seek_frac, v.seek);
            draw_chapter_gaps(cx, l.seek, v.chapters, None);
            if let Some(ab) = ab {
                draw_ab_marks(cx, l.seek, ab, None);
            }
        }
        _ => {
            let parts = crate::ui::layout::slider_parts(l.seek, v.seek_frac, cx.s);
            let band = match ab {
                Some((a, Some(b))) => Some(ab_band(cx, l.seek, parts.track, a, b)),
                _ => None,
            };
            let look = SliderLook {
                thumb: v.seek,
                focused: false,
                hide_disabled_thumb: true,
            };
            controls::draw_slider_band(cx, &parts, look, band);
            if v.seek != ThumbState::Disabled {
                draw_chapter_gaps(cx, l.seek, v.chapters, Some(parts));
            }
            if let Some(ab) = ab {
                draw_ab_marks(cx, l.seek, ab, Some(parts));
            }
        }
    }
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

/// The x of a fraction of the track on the seekbar: along the thumb's travel,
/// like clicks and chapter gaps.
fn seek_x(cx: &Ctx, hit: Rect, f: f32) -> i32 {
    let d = cx.px(SLIDER_THUMB);
    let travel = (hit.w - d).max(0);
    hit.x + d / 2 + (travel as f32 * f.clamp(0.0, 1.0)).round() as i32
}

/// The A-B loop's span on the slider track (Faz 43): a pill between the track
/// and the fill, `accent` 40 % over `slider.track`.
fn ab_band(cx: &Ctx, hit: Rect, track: Rect, a: f32, b: f32) -> (Rect, crate::geom::Color) {
    let (xa, xb) = (seek_x(cx, hit, a), seek_x(cx, hit, b));
    let r = Rect::new(xa, track.y, (xb - xa).max(track.h), track.h);
    (r, cx.t.accent.mix(cx.t.slider_track, 0.4))
}

/// The A-B loop's span behind the waveform's bars (Faz 43): a light tint,
/// `accent` 12 % over `chrome.bg`.
fn draw_ab_band(cx: &Ctx, hit: Rect, a: f32, b: f32) {
    let (xa, xb) = (seek_x(cx, hit, a), seek_x(cx, hit, b));
    let r = Rect::new(xa, hit.y, (xb - xa).max(1), hit.h);
    cx.c.fill(r, cx.t.accent.mix(cx.t.chrome_bg, 0.12));
}

/// A and B of the loop as 2 px `accent` marks (Faz 43): 3 px over and under
/// the slider track (not under the thumb), or the waveform's full height.
fn draw_ab_marks(
    cx: &Ctx,
    hit: Rect,
    (a, b): (f32, Option<f32>),
    slider: Option<crate::ui::layout::SliderParts>,
) {
    let g = cx.px(2).max(1);
    for f in std::iter::once(a).chain(b) {
        let x = seek_x(cx, hit, f);
        let mark = match slider {
            Some(p) if x + g > p.knob.x && x - g < p.knob.right() => continue,
            Some(p) => {
                let out = cx.px(3);
                Rect::new(x - g / 2, p.track.y - out, g, p.track.h + 2 * out)
            }
            None => Rect::new(x - g / 2, hit.y, g, hit.h),
        };
        cx.c.fill(mark, cx.t.accent);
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

    /// Faz 43: the A-B loop on the seekbar — on the slider a lighter accent
    /// pill from A to B between the track and the fill and 2 px accent marks
    /// over and under the track; on the waveform a light tint behind the bars
    /// and full-height marks. Without a loop nothing changes.
    #[test]
    fn ab_loop_marks_the_seekbar() {
        use super::BtnState;
        use super::{draw, ThumbState, ToolbarView};
        use crate::geom::Rect;
        use crate::ui::draw::Ctx;
        use crate::ui::tokens::Tokens;
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let t = Tokens::light();
        let (wd, ht) = (800u32, 34u32);
        let l = crate::ui::layout::toolbar(Rect::new(0, 0, wd as i32, ht as i32), 1.0);
        let render = |ab: Option<(f32, Option<f32>)>,
                      wave: Option<&crate::audio::waveform::Waveform>| {
            let target = gfx.bitmap_target(wd, ht).expect("target");
            target
                .draw(&gfx, |c| {
                    c.clear(t.chrome_bg);
                    let cx = Ctx::new(c, &t, 1.0);
                    let v = ToolbarView {
                        buttons: vec![BtnState::Normal; 6],
                        checked: Vec::new(),
                        focused_button: None,
                        combo_text: "Default",
                        combo_hover: false,
                        combo_open: false,
                        combo_focus: false,
                        seek_frac: 0.1,
                        seek: ThumbState::Normal,
                        volume_frac: 1.0,
                        volume: ThumbState::Normal,
                        waveform: wave,
                        chapters: &[],
                        ab,
                    };
                    draw(&cx, Rect::new(0, 0, wd as i32, ht as i32), &l, &v);
                })
                .expect("draw");
            target.pixels().expect("pixels")
        };
        let at = |px: &[u32], x: i32, y: i32| px[(y as u32 * wd + x as u32) as usize] & 0xFF_FFFF;
        let s = l.seek;
        let travel = s.w - 18;
        let x_of = |f: f32| s.x + 9 + (travel as f32 * f).round() as i32;
        let parts = crate::ui::layout::slider_parts(s, 0.1, 1.0);
        let mid = parts.track.y + parts.track.h / 2;
        let plain = render(None, None);
        let looped = render(Some((0.5, Some(0.75))), None);
        // Inside the span: the band; outside it the track as before.
        let x = x_of(0.6);
        assert_eq!(at(&plain, x, mid), t.slider_track.to_rgb());
        assert_eq!(
            at(&looped, x, mid),
            t.accent.mix(t.slider_track, 0.4).to_rgb()
        );
        assert_eq!(at(&looped, x_of(0.9), mid), t.slider_track.to_rgb());
        // The marks reach 3 px over the track.
        let over = parts.track.y - 2;
        assert_eq!(at(&plain, x_of(0.5), over), t.chrome_bg.to_rgb());
        assert_eq!(at(&looped, x_of(0.5), over), t.accent.to_rgb());
        assert_eq!(at(&looped, x_of(0.75), over), t.accent.to_rgb());
        // A alone: the A mark, no band.
        let only_a = render(Some((0.5, None)), None);
        assert_eq!(at(&only_a, x_of(0.5), over), t.accent.to_rgb());
        assert_eq!(at(&only_a, x, mid), t.slider_track.to_rgb());
        // Everything else is the plain seekbar.
        let same = |a: &[u32], b: &[u32]| {
            (0..ht as i32)
                .all(|y| (0..s.x + 9 + travel / 2 - 2).all(|x| at(a, x, y) == at(b, x, y)))
        };
        assert!(same(&plain, &looped), "left of A");
        // The waveform: the tint in the gaps between the bars inside the span.
        use crate::audio::waveform::{level, Column, Waveform};
        let w = Waveform::new(
            vec![
                Column {
                    peak: level(0.2),
                    rms: level(0.1),
                };
                64
            ],
            60_000,
        );
        let wave = render(Some((0.5, Some(0.75))), Some(&w));
        let wave_plain = render(None, Some(&w));
        let top = s.y + 1;
        assert_eq!(at(&wave_plain, x, top), t.chrome_bg.to_rgb());
        assert_eq!(at(&wave, x, top), t.accent.mix(t.chrome_bg, 0.12).to_rgb());
        assert_eq!(at(&wave, x_of(0.9), top), t.chrome_bg.to_rgb());
        assert_eq!(at(&wave, x_of(0.5), top), t.accent.to_rgb());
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

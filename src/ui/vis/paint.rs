//! Painting of the visualization panels (Faz 32): the flat look of the other
//! panels — surface background, solid accent, the secondary text colour for
//! scales and held peaks, the base font with tabular digits. Each panel works from
//! the custom layout's smallest place (180×96 design pixels) at any scale.

use super::{db_frac, freq_pos, Mode, Spectrogram, VisKind, VisState, BANDS, FLOOR_DB};
use crate::geom::{Color, Rect};
use crate::sys::d2d::{Align, PixelImage};
use crate::ui::draw::{Ctx, W_REGULAR};
use std::sync::atomic::{AtomicU64, Ordering};

/// Padding around each panel's drawing (design pixels).
pub const PAD: i32 = 8;
/// Height of a scale's label row.
const LABEL_H: i32 = 16;
/// Spectrum bar pitch when the count follows the width.
const BAR_PITCH: i32 = 8;
/// Exponent of the spectrogram's colour ramp.
const RAMP_EASE: f32 = 1.3;

/// The drawing area of a panel (`r` minus its padding).
pub fn area(r: Rect, s: f32) -> Rect {
    r.inset_all(crate::geom::px(PAD, s))
}

/// The spectrogram's image area (its buffer is this size).
pub fn spectrogram_area(r: Rect, s: f32) -> Rect {
    area(r, s)
}

/// Paints panel `kind` in `r`.
pub fn panel(cx: &Ctx, v: &VisState, kind: VisKind, r: Rect) {
    if r.is_empty() {
        return;
    }
    let t = cx.t;
    cx.c.fill(r, t.surface);
    match v.mode {
        Mode::Idle => note(cx, kind.name(), r),
        Mode::Dop => note(cx, crate::t!("vis.dop"), r),
        Mode::Live => match kind {
            VisKind::Spectrum => spectrum(cx, v, area(r, cx.s)),
            VisKind::PeakMeter => meter(cx, v, area(r, cx.s)),
            VisKind::Spectrogram => spectrogram(cx, &v.spectrogram, area(r, cx.s)),
            VisKind::Oscilloscope => scope(cx, v, area(r, cx.s)),
        },
    }
}

/// A short centred text: the panel's name when stopped, the DoP note.
fn note(cx: &Ctx, text: &str, r: Rect) {
    cx.c.text(text, r, &cx.style(cx.t.text_secondary).align(Align::Center));
}

/// Bars the spectrum shows in `w` pixels: the chosen count, at most one per two
/// pixels; 0 follows the width.
pub fn bar_count(chosen: u16, w: i32, s: f32) -> usize {
    let w = w.max(0) as usize;
    let fit = (w / 2).max(1);
    match chosen {
        0 => (w / crate::geom::px(BAR_PITCH, s).max(1) as usize)
            .clamp(8, 128)
            .min(fit),
        n => usize::from(n).min(fit),
    }
}

/// Labels of the frequency axis for an axis `w` pixels wide.
fn freq_labels(wide: bool) -> &'static [(f32, &'static str)] {
    if wide {
        &[
            (50.0, "50"),
            (100.0, "100"),
            (200.0, "200"),
            (500.0, "500"),
            (1000.0, "1k"),
            (2000.0, "2k"),
            (5000.0, "5k"),
            (10_000.0, "10k"),
        ]
    } else {
        &[(100.0, "100"), (1000.0, "1k"), (10_000.0, "10k")]
    }
}

fn spectrum(cx: &Ctx, v: &VisState, a: Rect) {
    let t = cx.t;
    let range = v.opts.range(VisKind::Spectrum);
    let labels = a.h >= cx.px(72);
    let label_h = if labels { cx.px(LABEL_H) } else { 0 };
    let bars = Rect::new(a.x, a.y, a.w, (a.h - label_h - cx.px(2)).max(0));
    if bars.h <= 0 || bars.w <= 0 {
        return;
    }
    // Grid every 20 dB while the lines stay apart.
    let step = if bars.h as f32 * 20.0 / range >= cx.px(14) as f32 {
        20
    } else {
        40
    };
    let mut db = step;
    while (db as f32) < range {
        let y = bars.bottom() - (bars.h as f32 * (1.0 - db as f32 / range)).round() as i32;
        cx.c.hline(bars.x, y, bars.w, t.line_soft);
        db += step;
    }
    let n = bar_count(v.opts.bars, bars.w, cx.s);
    let cap = cx.px(2).max(1);
    for i in 0..n {
        let x0 = bars.x + (i as i64 * bars.w as i64 / n as i64) as i32;
        let x1 = bars.x + ((i as i64 + 1) * bars.w as i64 / n as i64) as i32;
        let slot = x1 - x0;
        let gap = if slot >= 5 {
            cx.px(2).min(slot / 3).max(1)
        } else {
            i32::from(slot >= 2)
        };
        let bw = (slot - gap).max(1);
        let (level, peak) = v.spectrum.range_max(i * BANDS / n, (i + 1) * BANDS / n);
        let h = (db_frac(level, range) * bars.h as f32).round() as i32;
        if h > 0 {
            cx.c.fill(Rect::new(x0, bars.bottom() - h, bw, h), t.accent);
        }
        if v.opts.spectrum_peaks && peak > -range && peak > FLOOR_DB {
            let y = bars.bottom() - (db_frac(peak, range) * bars.h as f32).round() as i32;
            let y = y.clamp(bars.y, bars.bottom() - cap);
            cx.c.fill(Rect::new(x0, y, bw, cap), t.text_secondary);
        }
    }
    cx.c.hline(bars.x, bars.bottom(), bars.w, t.line);
    if labels {
        let row = Rect::new(a.x, a.bottom() - label_h, a.w, label_h);
        axis_labels(
            cx,
            row,
            freq_labels(a.w >= cx.px(300))
                .iter()
                .map(|(f, s)| (freq_pos(*f), *s)),
        );
    }
}

/// Labels centred at fractions of `row`'s width, in the order given (the first
/// ones win): one that would overlap a label already drawn is left out. Returns
/// the fractions drawn.
fn axis_labels<'a>(cx: &Ctx, row: Rect, items: impl Iterator<Item = (f32, &'a str)>) -> Vec<f32> {
    let style = cx
        .style(cx.t.text_secondary)
        .align(Align::Center)
        .tnum(true);
    let gap = cx.px(6);
    let mut taken: Vec<(i32, i32)> = Vec::new();
    let mut drawn = Vec::new();
    for (pos, text) in items {
        let w = cx.measure(text, W_REGULAR) + 2;
        let x = row.x + (pos * row.w as f32).round() as i32 - w / 2;
        let x = x.clamp(row.x, (row.right() - w).max(row.x));
        if taken.iter().any(|&(a, b)| x < b + gap && x + w + gap > a) {
            continue;
        }
        cx.c.text(text, Rect::new(x, row.y, w, row.h), &style);
        taken.push((x, x + w));
        drawn.push(pos);
    }
    drawn
}

/// Channel names of the meter.
fn channel_label(c: usize, channels: usize) -> &'static str {
    const NUM: [&str; 8] = ["1", "2", "3", "4", "5", "6", "7", "8"];
    match (channels, c) {
        (1, _) => "M",
        (2, 0) => "L",
        (2, _) => "R",
        (_, c) => NUM[c.min(7)],
    }
}

/// A dB value for the meter's readout ("−3.2", "−∞" below the scale).
pub fn db_text(db: f32, range: f32) -> String {
    if db <= -range || db <= FLOOR_DB {
        "\u{2212}\u{221E}".to_string()
    } else if db >= -0.05 {
        "0.0".to_string()
    } else {
        format!("\u{2212}{:.1}", -db)
    }
}

/// Peak meter geometry for `a` and `channels`: rows, label and readout widths.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MeterRects {
    pub bars: [Rect; 8],
    pub labels: bool,
    pub label_w: i32,
    pub readout_w: i32,
    pub clip_w: i32,
    pub scale: Rect,
}

/// The meter's rows in `a`: the bars, then their dB scale right under them, the
/// group centred vertically.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct MeterRows {
    /// Top of the first bar.
    top: i32,
    row_h: i32,
    gap: i32,
    /// Height of all the bars and the gaps between them.
    rows: i32,
    scale_gap: i32,
    scale_h: i32,
}

fn meter_rows(a: Rect, channels: usize, s: f32) -> MeterRows {
    let px = |v: i32| crate::geom::px(v, s);
    let ch = channels.clamp(1, 8) as i32;
    let font_h = px(LABEL_H);
    let scale_gap = px(3);
    let scale_h = if a.h >= ch * px(4) + font_h + scale_gap {
        font_h
    } else {
        0
    };
    let avail = (a.h - scale_h - if scale_h > 0 { scale_gap } else { 0 }).max(0);
    let gap = if avail >= ch * px(10) { px(4) } else { 1 };
    let row_h = ((avail - gap * (ch - 1)) / ch).clamp(1, px(18));
    let rows = row_h * ch + gap * (ch - 1);
    let total = rows + if scale_h > 0 { scale_gap + scale_h } else { 0 };
    MeterRows {
        top: a.y + (a.h - total).max(0) / 2,
        row_h,
        gap,
        rows,
        scale_gap,
        scale_h,
    }
}

/// The part of panel `kind` in `r` that a tick changes (the rest, such as the
/// scales and the padding, stays): repainting only it keeps the refresh cheap.
pub fn live_rect(kind: VisKind, r: Rect, s: f32, channels: usize) -> Rect {
    let px = |v: i32| crate::geom::px(v, s);
    let a = area(r, s);
    match kind {
        VisKind::Spectrum => {
            let label_h = if a.h >= px(72) { px(LABEL_H) } else { 0 };
            let bars_h = (a.h - label_h - px(2)).max(0);
            // The bars and their baseline.
            Rect::new(a.x, a.y, a.w, (bars_h + 1).min(a.h))
        }
        VisKind::PeakMeter => {
            // The rows right of the channel names.
            let m = meter_rows(a, channels, s);
            let label_w = if m.row_h >= px(12) { px(16) } else { 0 };
            Rect::new(a.x + label_w, m.top, a.w - label_w, m.rows)
        }
        VisKind::Spectrogram => a,
        // The line's width reaches a little past the area.
        VisKind::Oscilloscope => a.inset_all(-px(2)).intersect(&r),
    }
}

/// Lays the meter out in `a` ([`meter_rows`] plus the columns).
pub fn meter_rects(cx: &Ctx, a: Rect, channels: usize) -> MeterRects {
    let ch = channels.clamp(1, 8) as i32;
    let MeterRows {
        top,
        row_h,
        gap,
        rows,
        scale_gap,
        scale_h,
    } = meter_rows(a, channels, cx.s);
    let labels = row_h >= cx.px(12);
    let label_w = if labels { cx.px(16) } else { 0 };
    let readout_w = if labels && a.w >= cx.px(150) {
        cx.measure("\u{2212}88.8", W_REGULAR) + cx.px(6)
    } else {
        0
    };
    let clip_w = cx.px(6);
    let bar_x = a.x + label_w;
    let bar_w = (a.w - label_w - readout_w - clip_w - cx.px(3)).max(1);
    let mut bars = [Rect::ZERO; 8];
    for (i, b) in bars.iter_mut().enumerate().take(ch as usize) {
        *b = Rect::new(bar_x, top + i as i32 * (row_h + gap), bar_w, row_h);
    }
    let scale = if scale_h > 0 {
        Rect::new(bar_x, top + rows + scale_gap, bar_w, scale_h)
    } else {
        Rect::ZERO
    };
    MeterRects {
        bars,
        labels,
        label_w,
        readout_w,
        clip_w,
        scale,
    }
}

fn meter(cx: &Ctx, v: &VisState, a: Rect) {
    let t = cx.t;
    let m = &v.meter;
    let range = v.opts.range(VisKind::PeakMeter);
    let ch = m.channels.clamp(1, 8);
    let g = meter_rects(cx, a, ch);
    let soft = t.accent.mix(t.surface, 0.45);
    let label = cx.style(t.text_secondary).align(Align::Center);
    let readout = cx.style(t.text).align(Align::Right).tnum(true);
    for c in 0..ch {
        let b = g.bars[c];
        let frac_x = |db: f32| (db_frac(db, range) * b.w as f32).round() as i32;
        cx.c.fill(b, t.line_soft);
        let p = frac_x(m.peak[c]);
        if p > 0 {
            cx.c.fill(Rect::new(b.x, b.y, p, b.h), soft);
        }
        let r = frac_x(m.rms[c]);
        if r > 0 {
            cx.c.fill(Rect::new(b.x, b.y, r, b.h), t.accent);
        }
        if v.opts.meter_peaks && m.hold[c] > -range {
            let x = (b.x + frac_x(m.hold[c])).min(b.right()) - cx.px(2).max(1);
            cx.c.fill(Rect::new(x.max(b.x), b.y, cx.px(2).max(1), b.h), t.text);
        }
        // Clip mark: lit for a while after a sample reached 0 dBFS.
        let clip = Rect::new(b.right() + cx.px(3), b.y, g.clip_w, b.h);
        if m.clip[c] > 0.0 {
            cx.c.fill(clip, t.text);
        } else {
            cx.c.frame(clip, t.line, 1);
        }
        if g.labels {
            let lr = Rect::new(a.x, b.y, g.label_w, b.h);
            cx.c.text(channel_label(c, ch), lr, &label);
        }
        if g.readout_w > 0 {
            let shown = if v.opts.meter_peaks {
                m.hold[c]
            } else {
                m.peak[c]
            };
            let rr = Rect::new(a.right() - g.readout_w, b.y, g.readout_w, b.h);
            cx.c.text(&db_text(shown, range), rr, &readout);
        }
    }
    if !g.scale.is_empty() {
        let marks: &[i32] = &[0, -3, -6, -10, -20, -30, -40, -50, -60, -70, -80, -90];
        let texts: Vec<(f32, String)> = marks
            .iter()
            .filter(|d| (**d as f32) >= -range)
            .map(|d| {
                let text = if *d == 0 {
                    "0".to_string()
                } else {
                    format!("\u{2212}{}", -d)
                };
                (db_frac(*d as f32, range), text)
            })
            .collect();
        // From 0 dB down, so the top of the scale always has its label; a tick
        // over each label.
        let row = g.scale.inset(cx.px(2), 0, 0, 0);
        for pos in axis_labels(cx, row, texts.iter().map(|(p, s)| (*p, s.as_str()))) {
            let x = g.scale.x + (pos * g.scale.w as f32).round() as i32;
            cx.c.vline(x.min(g.scale.right() - 1), g.scale.y, cx.px(3), t.line);
        }
    }
}

/// Unique ids for the spectrogram images (high byte tagged, as the covers').
fn next_image_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    0x5C << 56 | NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The spectrogram as a bitmap: kept from paint to paint, scrolled by the columns
/// added since, rebuilt when the size or the theme changes.
#[derive(Debug)]
pub struct SpectrogramImage {
    img: PixelImage,
    rev: u64,
    colors: [Color; 3],
    valid: bool,
    lut: Vec<[u8; 4]>,
}

impl Default for SpectrogramImage {
    fn default() -> SpectrogramImage {
        SpectrogramImage::new()
    }
}

/// The colour ramp: background → accent → foreground, eased so that the
/// faint floor of the range stays close to the background.
pub fn ramp(bg: Color, accent: Color, fg: Color) -> Vec<[u8; 4]> {
    (0..256)
        .map(|i| {
            let v = (i as f32 / 255.0).powf(RAMP_EASE);
            let c = if v < 0.5 {
                accent.mix(bg, v * 2.0)
            } else {
                fg.mix(accent, (v - 0.5) * 2.0)
            };
            [c.b, c.g, c.r, 0xFF]
        })
        .collect()
}

impl SpectrogramImage {
    pub fn new() -> SpectrogramImage {
        SpectrogramImage {
            img: PixelImage {
                w: 0,
                h: 0,
                data: Vec::new(),
                id: next_image_id(),
            },
            rev: 0,
            colors: [Color::TRANSPARENT; 3],
            valid: false,
            lut: Vec::new(),
        }
    }

    /// Rebuild at the next paint.
    pub fn invalidate(&mut self) {
        self.valid = false;
    }

    pub fn id(&self) -> u64 {
        self.img.id
    }

    /// Brings the bitmap up to `s` in `colors` (background, accent, foreground).
    pub fn update(&mut self, s: &Spectrogram, colors: [Color; 3]) -> &PixelImage {
        let (w, h) = (s.w, s.h);
        let behind = s.rev.wrapping_sub(self.rev);
        let full = !self.valid
            || colors != self.colors
            || self.img.w as usize != w
            || self.img.h as usize != h
            || s.rev < self.rev
            || behind as usize >= w;
        if colors != self.colors || self.lut.is_empty() {
            self.lut = ramp(colors[0], colors[1], colors[2]);
            self.colors = colors;
        }
        if full {
            self.img.w = w as u32;
            self.img.h = h as u32;
            self.img.data.clear();
            self.img.data.resize(w * h * 4, 0);
            for x in 0..w {
                self.column(s, x);
            }
        } else if behind > 0 {
            let k = behind as usize;
            let stride = w * 4;
            for y in 0..h {
                let row = &mut self.img.data[y * stride..(y + 1) * stride];
                row.copy_within(k * 4.., 0);
            }
            for x in w - k..w {
                self.column(s, x);
            }
        }
        self.rev = s.rev;
        self.valid = true;
        &self.img
    }

    /// Writes column `x` (0: the oldest) of `s` into the bitmap.
    fn column(&mut self, s: &Spectrogram, x: usize) {
        let stride = s.w * 4;
        for (y, v) in s.column(x).iter().enumerate() {
            let at = y * stride + x * 4;
            self.img.data[at..at + 4].copy_from_slice(&self.lut[usize::from(*v)]);
        }
    }
}

fn spectrogram(cx: &Ctx, s: &Spectrogram, a: Rect) {
    if s.w == 0 || s.h == 0 || a.is_empty() {
        return;
    }
    let t = cx.t;
    let mut cache = s.image.borrow_mut();
    let img = cache.update(s, [t.surface, t.accent, t.text]);
    cx.c.image_fresh(img, a);
}

/// Points of a polyline through `samples` across `a`, centred on its middle:
/// one sample per point when they fit, else each pixel column's lowest and
/// highest sample (in the order they came) so that nothing is lost.
pub fn scope_points(samples: &[f32], a: Rect, stroke: f32) -> Vec<(f32, f32)> {
    let n = samples.len();
    if n < 2 || a.w < 2 || a.h < 2 {
        return Vec::new();
    }
    let mid = a.y as f32 + a.h as f32 / 2.0;
    let amp = (a.h as f32 / 2.0 - stroke).max(1.0);
    let y = |v: f32| mid - v.clamp(-1.0, 1.0) * amp;
    let w = a.w as usize;
    if n <= w {
        let step = (a.w - 1) as f32 / (n - 1) as f32;
        return samples
            .iter()
            .enumerate()
            .map(|(i, v)| (a.x as f32 + 0.5 + i as f32 * step, y(*v)))
            .collect();
    }
    let mut pts = Vec::with_capacity(w * 2);
    for x in 0..w {
        let s0 = x * n / w;
        let s1 = ((x + 1) * n / w).max(s0 + 1);
        let col = &samples[s0..s1];
        let (mut lo, mut hi) = (f32::MAX, f32::MIN);
        let (mut lo_i, mut hi_i) = (0, 0);
        for (i, v) in col.iter().enumerate() {
            if *v < lo {
                lo = *v;
                lo_i = i;
            }
            if *v > hi {
                hi = *v;
                hi_i = i;
            }
        }
        let px = a.x as f32 + x as f32 + 0.5;
        if lo_i <= hi_i {
            pts.push((px, y(lo)));
            pts.push((px, y(hi)));
        } else {
            pts.push((px, y(hi)));
            pts.push((px, y(lo)));
        }
    }
    pts
}

fn scope(cx: &Ctx, v: &VisState, a: Rect) {
    let t = cx.t;
    if a.is_empty() {
        return;
    }
    let mid = a.y + a.h / 2;
    cx.c.hline(a.x, mid, a.w, t.line);
    let stroke = (1.5 * cx.s).max(1.0);
    if !v.scope.right.is_empty() {
        let pts = scope_points(&v.scope.right, a, stroke);
        cx.c.polyline(&pts, stroke, t.text_secondary);
    }
    let pts = scope_points(&v.scope.left, a, stroke);
    cx.c.polyline(&pts, stroke, t.accent);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_counts_follow_the_width() {
        assert_eq!(bar_count(0, 164, 1.0), 20);
        assert_eq!(bar_count(0, 246, 1.5), 20);
        assert_eq!(bar_count(0, 40, 1.0), 8);
        assert_eq!(bar_count(0, 4000, 1.0), 128);
        assert_eq!(bar_count(64, 164, 1.0), 64);
        // At most one bar per two pixels.
        assert_eq!(bar_count(128, 164, 1.0), 82);
        assert_eq!(bar_count(16, 0, 1.0), 1);
    }

    #[test]
    fn readouts_and_channel_names() {
        assert_eq!(db_text(-3.25, 60.0), "\u{2212}3.2");
        assert_eq!(db_text(-0.01, 60.0), "0.0");
        assert_eq!(db_text(-75.0, 60.0), "\u{2212}\u{221E}");
        assert_eq!(db_text(FLOOR_DB, 120.0), "\u{2212}\u{221E}");
        assert_eq!(channel_label(0, 2), "L");
        assert_eq!(channel_label(1, 2), "R");
        assert_eq!(channel_label(0, 1), "M");
        assert_eq!(channel_label(5, 6), "6");
    }

    #[test]
    fn the_ramp_runs_from_background_through_accent_to_foreground() {
        let bg = Color::hex(0xFFFFFF);
        let accent = Color::hex(0x00796B);
        let fg = Color::hex(0x202124);
        let lut = ramp(bg, accent, fg);
        assert_eq!(lut.len(), 256);
        assert_eq!(lut[0], [0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(lut[255], [0x24, 0x21, 0x20, 0xFF]);
        // The accent sits where the eased ramp reaches its middle.
        let at = (255.0 * 0.5f32.powf(1.0 / RAMP_EASE)).round() as usize;
        let mid = lut[at];
        assert!((i32::from(mid[1]) - 0x79).abs() <= 3, "{mid:?}");
        // Darker (for a light background) all the way.
        assert!(lut.windows(2).all(|w| w[1][1] <= w[0][1].saturating_add(1)));
    }

    #[test]
    fn scope_points_keep_the_envelope() {
        let a = Rect::new(10, 20, 100, 50);
        // Fewer samples than pixels: one point each, end to end.
        let pts = scope_points(&[0.0, 1.0, -1.0], a, 1.0);
        assert_eq!(pts.len(), 3);
        assert_eq!(pts[0], (10.5, 45.0));
        assert_eq!(pts[2].0, 109.5);
        assert_eq!(pts[1].1, 21.0);
        assert_eq!(pts[2].1, 69.0);
        // More: two points per column, the extremes of its samples.
        let samples: Vec<f32> = (0..1000)
            .map(|i| if i % 2 == 0 { 0.5 } else { -0.5 })
            .collect();
        let pts = scope_points(&samples, a, 1.0);
        assert_eq!(pts.len(), 200);
        assert!(pts
            .iter()
            .all(|p| (p.1 - 33.0).abs() < 0.01 || (p.1 - 57.0).abs() < 0.01));
        assert!(scope_points(&[0.5], a, 1.0).is_empty());
    }

    /// Every panel, live and calm, at the custom layout's smallest place
    /// (180×96 design pixels) and larger, at scales 1 to 2: nothing is drawn
    /// outside the panel, and a live panel shows its picture.
    #[test]
    fn panels_fit_their_place_at_every_scale() {
        use crate::ui::theme::{resolve, SystemTheme, ThemeMode};
        use crate::ui::vis::{prime, Shown, VisKind, VisState};
        let _com = crate::sys::com::ComGuard::mta();
        let gfx = crate::sys::d2d::Gfx::new().expect("gfx");
        const OUTSIDE: u32 = 0xFFFF_00FF;
        for s in [1.0f32, 1.5, 2.0] {
            for (dw, dh) in [(180, 96), (300, 160)] {
                let (w, h) = (crate::geom::px(dw, s), crate::geom::px(dh, s));
                let r = Rect::new(7, 5, w, h);
                let inner = spectrogram_area(r, s);
                let shown = Shown {
                    spectrum: true,
                    meter: true,
                    spectrogram: Some((inner.w as usize, inner.h as usize)),
                    scope: true,
                };
                let mut live = VisState::default();
                prime(&mut live, &shown, true, 83_000);
                let calm = VisState::default();
                for mode in [ThemeMode::Light, ThemeMode::Dark] {
                    let t = resolve(mode, SystemTheme::default());
                    for kind in VisKind::ALL {
                        for (v, is_live) in [(&live, true), (&calm, false)] {
                            let target = gfx
                                .bitmap_target((w + 14) as u32, (h + 10) as u32)
                                .expect("target");
                            target
                                .draw(&gfx, |c| {
                                    c.fill(
                                        Rect::new(0, 0, w + 14, h + 10),
                                        Color::hex(OUTSIDE & 0xFF_FFFF),
                                    );
                                    panel(&Ctx::new(c, &t, s), v, kind, r);
                                })
                                .expect("draw");
                            let px = target.pixels().expect("pixels");
                            let stride = (w + 14) as usize;
                            let mut inside_marked = 0;
                            for (i, p) in px.iter().enumerate() {
                                let (x, y) = ((i % stride) as i32, (i / stride) as i32);
                                if r.contains(x, y) {
                                    inside_marked +=
                                        usize::from(*p != t.surface.to_rgb() | 0xFF00_0000);
                                } else {
                                    assert_eq!(*p, OUTSIDE, "{kind:?} {s} {dw}x{dh}: ({x},{y})");
                                }
                            }
                            let area = (w * h) as usize;
                            if is_live {
                                // The scope's line is thin: at least a quarter percent.
                                assert!(
                                    inside_marked * 400 > area,
                                    "{kind:?} {s}: {inside_marked}"
                                );
                            } else {
                                // Only the panel's name.
                                assert!(inside_marked * 10 < area, "{kind:?} {s}: {inside_marked}");
                                assert!(inside_marked > 0, "{kind:?}: the name is shown");
                            }
                        }
                    }
                }
            }
        }
    }

    /// What a tick repaints lies in the panel and holds every part that moves.
    #[test]
    fn live_parts_hold_what_moves() {
        for s in [1.0f32, 1.5, 2.0] {
            for (w, h) in [(180, 96), (240, 300), (300, 393)] {
                let r = Rect::new(10, 50, crate::geom::px(w, s), crate::geom::px(h, s));
                for kind in VisKind::ALL {
                    let live = live_rect(kind, r, s, 2);
                    assert!(!live.is_empty(), "{kind:?}");
                    assert_eq!(r.intersect(&live), live, "{kind:?} {s} {w}x{h}");
                }
                // The meter: its rows (bars, readouts, clip marks), not the scale
                // nor the channel names.
                for ch in [1usize, 2, 6, 8] {
                    let a = area(r, s);
                    let m = meter_rows(a, ch, s);
                    let live = live_rect(VisKind::PeakMeter, r, s, ch);
                    assert_eq!((live.y, live.h, live.right()), (m.top, m.rows, a.right()));
                    assert!(live.bottom() <= a.bottom());
                }
                let a = area(r, s);
                assert_eq!(live_rect(VisKind::Spectrogram, r, s, 2), a);
                let sp = live_rect(VisKind::Spectrum, r, s, 2);
                assert_eq!((sp.x, sp.y, sp.w), (a.x, a.y, a.w));
            }
        }
    }

    #[test]
    fn the_spectrogram_image_scrolls_with_its_columns() {
        let mut s = Spectrogram::default();
        s.fit(3, 2);
        let colors = [
            Color::hex(0x000000),
            Color::hex(0x808080),
            Color::hex(0xFFFFFF),
        ];
        let mut img = SpectrogramImage::new();
        let id = img.id();
        let p = img.update(&s, colors).clone();
        assert_eq!((p.w, p.h, p.data.len()), (3, 2, 24));
        assert!(p.data.chunks(4).all(|c| c == [0, 0, 0, 0xFF]));
        let mut raw = vec![FLOOR_DB; BANDS];
        raw[BANDS - 1] = 0.0;
        s.push(&raw, 90.0);
        let p = img.update(&s, colors).clone();
        // Newest column on the right: its top pixel at full intensity.
        assert_eq!(&p.data[8..12], &[0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(&p.data[0..4], &[0, 0, 0, 0xFF]);
        s.push(&vec![FLOOR_DB; BANDS], 90.0);
        let p = img.update(&s, colors).clone();
        assert_eq!(&p.data[4..8], &[0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(&p.data[8..12], &[0, 0, 0, 0xFF]);
        assert_eq!(p.id, id, "one bitmap, refreshed");
        // A new theme rebuilds every pixel.
        let dark = [
            Color::hex(0x101010),
            Color::hex(0x808080),
            Color::hex(0xFFFFFF),
        ];
        let p = img.update(&s, dark).clone();
        assert_eq!(&p.data[0..4], &[0x10, 0x10, 0x10, 0xFF]);
        assert_eq!(&p.data[4..8], &[0xFF, 0xFF, 0xFF, 0xFF]);
    }
}

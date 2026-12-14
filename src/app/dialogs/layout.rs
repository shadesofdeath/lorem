//! Customize Layout window (Faz 20, View › Layout › Customize…): where each panel
//! of the custom layout goes (hidden, or the top / bottom of the left / right
//! column), the playlist rows (compact or detailed) and three starting points.
//! A schematic preview follows every change; OK switches to the custom layout.
//! The visualization panels (Faz 32) are rows like the others.

use super::{Action, Buttons, DialogWin, Env};
use crate::geom::{px, Rect};
use crate::sys::d2d::{Align, BitmapTarget, Canvas, Gfx};
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::t;
use crate::ui::draw::{Ctx, W_SEMIBOLD};
use crate::ui::layout_c::{Density, Panel, Slot, Spec};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, ButtonLook, BUTTON_H};

const PAD: i32 = 12;
const LABEL_W: i32 = 96;
/// Client size at 96 DPI: 420 px high with four panels, one row more per panel.
const SIZE: (i32, i32) = (640, 275 + (BUTTON_H + ROW_GAP) * ROWS as i32);
const PREVIEW_H: i32 = 150;
const ROW_GAP: i32 = 6;
const SEG_MIN_W: i32 = 72;
const SEG_GAP: i32 = 4;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;

/// Panel rows, then the playlist rows row.
const ROWS: usize = Panel::ALL.len() + 1;
const DENSITY_ROW: usize = Panel::ALL.len();
/// The places of a panel row: hidden, then [`Slot::ALL`].
const PLACES: usize = Slot::ALL.len() + 1;

fn button_labels() -> [&'static str; 2] {
    [t!("common.ok"), t!("common.cancel")]
}

/// Library, Album art, Properties, Lyrics, Filter, the visualization panels,
/// the album grid, then the playlist manager (the order of [`Panel::ALL`]).
pub fn panel_label(p: Panel) -> &'static str {
    match p {
        Panel::Library => t!("dialog.layout.library"),
        Panel::Art => t!("dialog.layout.art"),
        Panel::Properties => t!("dialog.layout.properties"),
        Panel::Lyrics => t!("dialog.layout.lyrics"),
        Panel::Filter => t!("dialog.layout.filter"),
        Panel::Spectrum => t!("vis.spectrum"),
        Panel::PeakMeter => t!("vis.peak_meter"),
        Panel::Spectrogram => t!("vis.spectrogram"),
        Panel::Oscilloscope => t!("vis.oscilloscope"),
        Panel::AlbumGrid => t!("dialog.layout.album_grid"),
        Panel::PlaylistManager => t!("dialog.layout.playlist_manager"),
    }
}

/// Hidden, Left top, Left bottom, Right top, Right bottom.
fn place_labels() -> [&'static str; PLACES] {
    [
        t!("dialog.layout.hidden"),
        t!("dialog.layout.left_top"),
        t!("dialog.layout.left_bottom"),
        t!("dialog.layout.right_top"),
        t!("dialog.layout.right_bottom"),
    ]
}

/// Compact, Detailed (the order of [`Density::ALL`]).
fn density_labels() -> [&'static str; 2] {
    [t!("dialog.layout.compact"), t!("dialog.layout.detailed")]
}

/// Classic, Advanced, Playlist only.
fn preset_labels() -> [&'static str; 3] {
    [
        t!("dialog.layout.preset_classic"),
        t!("dialog.layout.preset_advanced"),
        t!("dialog.layout.preset_playlist"),
    ]
}

/// The label of row `row` (a panel, then Playlist rows:).
fn row_label(row: usize) -> &'static str {
    match Panel::ALL.get(row) {
        Some(p) => panel_label(*p),
        None => t!("dialog.layout.rows"),
    }
}

/// The selected entry of row `row` for `spec`.
fn selected(spec: &Spec, row: usize) -> usize {
    match Panel::ALL.get(row) {
        Some(p) => spec
            .slot_of(*p)
            .and_then(|s| Slot::ALL.iter().position(|x| *x == s))
            .map_or(0, |i| i + 1),
        None => Density::ALL
            .iter()
            .position(|d| *d == spec.density)
            .unwrap_or(0),
    }
}

/// Number of entries of row `row`.
fn entries(row: usize) -> usize {
    if row == DENSITY_ROW {
        Density::ALL.len()
    } else {
        PLACES
    }
}

/// `spec` with entry `i` of row `row` chosen.
pub fn choose(spec: &mut Spec, row: usize, i: usize) {
    match Panel::ALL.get(row) {
        Some(p) => {
            let slot = i.checked_sub(1).and_then(|k| Slot::ALL.get(k).copied());
            if i == 0 || slot.is_some() {
                spec.place(*p, slot);
            }
        }
        None => {
            if let Some(d) = Density::ALL.get(i) {
                spec.density = *d;
            }
        }
    }
}

/// Starting point `i`: classic, advanced, the playlist alone (keeping the rows).
pub fn preset(spec: &Spec, i: usize) -> Spec {
    match i {
        0 => Spec::classic(),
        1 => Spec::advanced(),
        _ => Spec::playlist_only(spec.density),
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Row(usize),
    Preset(usize),
    Button(usize),
}

#[derive(Clone, Debug, Default)]
struct Layout {
    preview: Rect,
    hint: Rect,
    /// Label area and entries of every row.
    labels: [Rect; ROWS],
    rows: [Vec<Rect>; ROWS],
    preset_label: Rect,
    presets: [Rect; 3],
}

pub struct LayoutDialog {
    pub d: DialogWin,
    spec: Spec,
    buttons: Buttons,
    focus: Focus,
    /// Focus rectangles appear once the keyboard is used (as in Windows).
    cues: bool,
    /// (row, entry) under the pointer; a starting point button is row `ROWS`.
    hover: Option<(usize, usize)>,
    l: Layout,
}

impl LayoutDialog {
    /// The window, starting from the current custom layout `spec`.
    pub fn open(owner: WindowId, env: &Env, spec: Spec) -> Option<LayoutDialog> {
        let d = DialogWin::create(owner, t!("dialog.layout.title"), SIZE, SIZE, false, env.t)?;
        let mut dlg = LayoutDialog {
            d,
            spec: spec.normalized(),
            buttons: Buttons::new(&button_labels(), Some(0)),
            focus: Focus::Row(0),
            cues: false,
            hover: None,
            l: Layout::default(),
        };
        dlg.layout(env);
        dlg.d.win.show(window::Show::Normal);
        dlg.d.win.focus();
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
        self.d.win.focus();
    }

    pub fn retheme(&mut self, env: &Env) {
        self.d.retheme(env.t);
        self.relabel(env);
    }

    /// The interface language changed (§18): title and a new layout (the
    /// buttons follow their texts).
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("dialog.layout.title"));
        self.layout(env);
        self.d.win.invalidate();
    }

    fn layout(&mut self, env: &Env) {
        self.l = compute_layout(
            env.gfx,
            (self.d.w, self.d.h),
            self.d.scale,
            &mut self.buttons,
        );
    }

    fn accept(&mut self, out: &mut Vec<Action>) {
        out.push(Action::ApplyLayout(self.spec));
        out.push(Action::Close);
    }

    fn press(&mut self, i: usize, out: &mut Vec<Action>) {
        match i {
            0 => self.accept(out),
            _ => out.push(Action::Close),
        }
    }

    fn set_focus(&mut self, f: Focus) {
        self.focus = f;
        self.d.win.invalidate();
    }

    fn order() -> Vec<Focus> {
        let mut order: Vec<Focus> = (0..ROWS).map(Focus::Row).collect();
        order.extend((0..3).map(Focus::Preset));
        order.extend((0..2).map(Focus::Button));
        order
    }

    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let order = Self::order();
        let cur = order.iter().position(|&f| f == self.focus).unwrap_or(0);
        let n = order.len();
        let next = if back {
            (cur + n - 1) % n
        } else {
            (cur + 1) % n
        };
        if let Some(&f) = order.get(next) {
            self.set_focus(f);
        }
    }

    /// The entry under (`x`, `y`): (row, entry), a starting point as row `ROWS`.
    fn entry_at(&self, x: i32, y: i32) -> Option<(usize, usize)> {
        for (row, rects) in self.l.rows.iter().enumerate() {
            if let Some(i) = rects.iter().position(|r| r.contains(x, y)) {
                return Some((row, i));
            }
        }
        self.l
            .presets
            .iter()
            .position(|r| r.contains(x, y))
            .map(|i| (ROWS, i))
    }

    fn pick(&mut self, row: usize, i: usize) {
        if row == ROWS {
            self.spec = preset(&self.spec, i);
        } else {
            choose(&mut self.spec, row, i);
        }
        self.d.win.invalidate();
    }

    pub fn on_event(&mut self, env: &Env, ev: Event, out: &mut Vec<Action>) -> Option<isize> {
        match ev {
            Event::Paint => {
                self.paint(env);
                Some(0)
            }
            Event::Size {
                w, h, minimized, ..
            } => {
                if !minimized {
                    self.d.resized(w, h);
                    self.layout(env);
                }
                Some(0)
            }
            Event::DpiChanged { dpi } => {
                self.d.scale = dpi as f32 / 96.0;
                self.retheme(env);
                None
            }
            Event::KeyDown { vk, mods, .. } => {
                match vk {
                    VK_ESCAPE => out.push(Action::Close),
                    VK_TAB => self.next_focus(mods.shift),
                    VK_LEFT | VK_RIGHT => {
                        self.cues = true;
                        match self.focus {
                            Focus::Row(row) => {
                                let cur = selected(&self.spec, row);
                                let next = if vk == VK_LEFT {
                                    cur.saturating_sub(1)
                                } else {
                                    (cur + 1).min(entries(row) - 1)
                                };
                                self.pick(row, next);
                            }
                            Focus::Preset(i) => {
                                let next = if vk == VK_LEFT {
                                    i.saturating_sub(1)
                                } else {
                                    (i + 1).min(2)
                                };
                                self.set_focus(Focus::Preset(next));
                            }
                            Focus::Button(i) => {
                                let next = if vk == VK_LEFT { 0 } else { 1 };
                                if next != i {
                                    self.set_focus(Focus::Button(next));
                                }
                            }
                        }
                    }
                    VK_UP | VK_DOWN => {
                        self.cues = true;
                        if let Focus::Row(row) = self.focus {
                            let next = if vk == VK_UP {
                                row.saturating_sub(1)
                            } else {
                                (row + 1).min(ROWS - 1)
                            };
                            self.set_focus(Focus::Row(next));
                        }
                    }
                    VK_RETURN | VK_SPACE => match self.focus {
                        Focus::Button(i) => self.press(i, out),
                        Focus::Preset(i) => self.pick(ROWS, i),
                        Focus::Row(_) if vk == VK_RETURN => self.accept(out),
                        Focus::Row(_) => {}
                    },
                    _ => {}
                }
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                let e = self.entry_at(x, y);
                let changed = self.buttons.hover_at(x, y) || e != self.hover;
                self.hover = e;
                if changed {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.buttons.hover = None;
                self.hover = None;
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseDown {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                if let Some(i) = self.buttons.at(x, y) {
                    self.buttons.pressed = Some(i);
                    self.buttons.hover = Some(i);
                    self.d.win.set_capture();
                    self.set_focus(Focus::Button(i));
                } else if let Some((row, i)) = self.entry_at(x, y) {
                    self.pick(row, i);
                    self.set_focus(if row == ROWS {
                        Focus::Preset(i)
                    } else {
                        Focus::Row(row)
                    });
                }
                Some(0)
            }
            Event::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                window::WindowId::release_capture();
                if let Some(i) = self.buttons.release(x, y) {
                    self.press(i, out);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.buttons.pressed = None;
                self.d.win.invalidate();
                Some(0)
            }
            Event::SetFocus | Event::KillFocus => {
                self.d.win.invalidate();
                Some(0)
            }
            Event::Close => {
                out.push(Action::Close);
                Some(0)
            }
            _ => None,
        }
    }

    fn paint(&mut self, env: &Env) {
        let window_focus = self.cues && self.d.win.has_focus();
        let p = Paint {
            l: &self.l,
            spec: self.spec,
            hover: self.hover,
            buttons: &self.buttons,
            focus: window_focus.then_some(self.focus),
            size: (self.d.w, self.d.h),
            scale: self.d.scale,
        };
        self.d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

/// Width of the label column: [`LABEL_W`], wider for a longer translation.
fn label_w(gfx: &Gfx, s: f32) -> i32 {
    let base = px(LABEL_W, s);
    let font = crate::ui::draw::font(s, crate::ui::draw::W_REGULAR);
    let text = (0..ROWS)
        .map(row_label)
        .chain([t!("dialog.layout.start_from")])
        .map(|l| gfx.measure(l, font))
        .fold(0.0f32, f32::max);
    if text <= (base - px(8, s)) as f32 {
        base
    } else {
        text.ceil() as i32 + px(12, s)
    }
}

/// Places the preview, the hint, the rows, the starting points and OK / Cancel
/// in a `w`×`h` client area.
fn compute_layout(gfx: &Gfx, (w, h): (i32, i32), s: f32, buttons: &mut Buttons) -> Layout {
    let pad = px(PAD, s);
    let bh = px(BUTTON_H, s);
    let gap = px(SEG_GAP, s);
    let preview = Rect::new(pad, pad, (w - 2 * pad).max(0), px(PREVIEW_H, s));
    let hint = Rect::new(pad, preview.bottom() + px(4, s), preview.w, px(18, s));
    let x = pad + label_w(gfx, s);
    let seg_w = place_labels()
        .iter()
        .chain(density_labels().iter())
        .map(|l| controls::button_width(gfx, l, s))
        .max()
        .unwrap_or(0)
        .max(px(SEG_MIN_W, s));
    let mut l = Layout {
        preview,
        hint,
        ..Layout::default()
    };
    let mut y = hint.bottom() + px(8, s);
    for row in 0..ROWS {
        l.labels[row] = Rect::new(pad, y, x - pad, bh);
        l.rows[row] = (0..entries(row))
            .map(|i| Rect::new(x + i as i32 * (seg_w + gap), y, seg_w, bh))
            .collect();
        y += bh + px(ROW_GAP, s);
        if row + 1 == DENSITY_ROW {
            // A little air between the panels and the playlist rows.
            y += px(4, s);
        }
    }
    y += px(6, s);
    l.preset_label = Rect::new(pad, y, x - pad, bh);
    let mut px_x = x;
    for (i, label) in preset_labels().iter().enumerate() {
        let bw = controls::button_width(gfx, label, s).max(px(SEG_MIN_W, s));
        l.presets[i] = Rect::new(px_x, y, bw, bh);
        px_x += bw + px(6, s);
    }
    buttons.labels = button_labels().to_vec();
    buttons.layout(
        gfx,
        Rect::new(pad, h - pad - bh, (w - 2 * pad).max(0), bh),
        s,
    );
    l
}

/// Everything the window draws (shared by the window and snapshot mode).
struct Paint<'a> {
    l: &'a Layout,
    spec: Spec,
    hover: Option<(usize, usize)>,
    buttons: &'a Buttons,
    /// Keyboard focus (with its cue), when the window shows it.
    focus: Option<Focus>,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    let l = p.l;
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    let focus_row = match p.focus {
        Some(Focus::Row(r)) => Some(r),
        _ => None,
    };
    let focus_panel = focus_row.and_then(|r| Panel::ALL.get(r).copied());
    paint_preview(&cx, l.preview, &p.spec, focus_panel);
    cx.text(t!("dialog.layout.hint"), l.hint, t.text_secondary);
    for row in 0..ROWS {
        cx.text(row_label(row), l.labels[row], t.text);
        let labels: Vec<&str> = if row == DENSITY_ROW {
            density_labels().to_vec()
        } else {
            place_labels().to_vec()
        };
        let sel = selected(&p.spec, row);
        for (i, (r, text)) in l.rows[row].iter().zip(labels).enumerate() {
            let on = i == sel;
            let look = ButtonLook {
                hover: p.hover == Some((row, i)) && !on,
                pressed: on,
                focused: on && focus_row == Some(row),
                default: false,
                disabled: false,
            };
            controls::draw_button(&cx, *r, text, look);
        }
    }
    cx.text(t!("dialog.layout.start_from"), l.preset_label, t.text);
    for (i, (r, text)) in l.presets.iter().zip(preset_labels()).enumerate() {
        let look = ButtonLook {
            hover: p.hover == Some((ROWS, i)),
            pressed: false,
            focused: p.focus == Some(Focus::Preset(i)),
            default: false,
            disabled: false,
        };
        controls::draw_button(&cx, *r, text, look);
    }
    let button_focus = match p.focus {
        Some(Focus::Button(i)) => Some(i),
        _ => None,
    };
    p.buttons.draw(&cx, button_focus);
}

/// A small picture of the main window: menu and toolbar band, the columns with
/// their panels (the focused row's panel outlined in the accent colour), the
/// playlist with compact or detailed rows, and the status bar.
fn paint_preview(cx: &Ctx, r: Rect, spec: &Spec, focus: Option<Panel>) {
    let t = cx.t;
    let c = cx.c;
    c.fill(r, t.chrome_bg);
    c.frame(r, t.line, 1);
    let inner = r.inset_all(1);
    if inner.is_empty() {
        return;
    }
    let band = px(14, cx.s).min(inner.h);
    c.hline(inner.x, inner.y + band - 1, inner.w, t.line);
    let status = px(10, cx.s);
    c.hline(inner.x, inner.bottom() - status, inner.w, t.line);
    let gap = px(3, cx.s);
    let body = Rect::new(
        inner.x + gap,
        inner.y + band + gap,
        (inner.w - 2 * gap).max(0),
        (inner.h - band - status - 2 * gap).max(0),
    );
    let left: Vec<Panel> = spec.left.iter().flatten().copied().collect();
    let right: Vec<Panel> = spec.right.iter().flatten().copied().collect();
    // Default proportions of the main window (240 · playlist · 300 of 1280).
    let left_w = if left.is_empty() {
        0
    } else {
        body.w * 240 / 1280
    };
    let right_w = if right.is_empty() {
        0
    } else {
        body.w * 300 / 1280
    };
    let lgap = if left.is_empty() { 0 } else { gap };
    let rgap = if right.is_empty() { 0 } else { gap };
    let playlist = Rect::new(
        body.x + left_w + lgap,
        body.y,
        (body.w - left_w - right_w - lgap - rgap).max(0),
        body.h,
    );
    let column = |x: i32, w: i32, panels: &[Panel]| {
        let n = panels.len() as i32;
        if n == 0 || w <= 0 {
            return;
        }
        let h = (body.h - (n - 1) * gap) / n;
        for (i, p) in panels.iter().enumerate() {
            let pr = Rect::new(x, body.y + i as i32 * (h + gap), w, h);
            c.fill(pr, t.surface);
            if focus == Some(*p) {
                c.frame(pr, t.accent, px(2, cx.s).max(1));
            } else {
                c.frame(pr, t.line, 1);
            }
            let style = cx.style(t.text_secondary).align(Align::Center);
            c.text(panel_label(*p), pr.inset_all(px(2, cx.s)), &style);
        }
    };
    column(body.x, left_w, &left);
    column(playlist.right() + rgap, right_w, &right);
    // The playlist: a header, then a group header and rows.
    c.fill(playlist, t.surface);
    c.frame(playlist, t.line, 1);
    let pi = playlist.inset_all(1);
    if pi.is_empty() {
        return;
    }
    let head = px(17, cx.s).min(pi.h);
    c.fill(Rect::new(pi.x, pi.y, pi.w, head), t.header_bg);
    c.hline(pi.x, pi.y + head - 1, pi.w, t.line_header);
    let label_r = Rect::new(
        pi.x + px(6, cx.s),
        pi.y,
        (pi.w - px(12, cx.s)).max(0),
        head - 1,
    );
    c.text(
        t!("dialog.layout.playlist"),
        label_r,
        &cx.style_w(t.text_secondary, W_SEMIBOLD),
    );
    let detailed = spec.density == Density::Detailed;
    let row_h = px(if detailed { 9 } else { 8 }, cx.s).max(2);
    let group_h = px(if detailed { 18 } else { 10 }, cx.s);
    let mut y = pi.y + head + px(2, cx.s);
    let pad = px(4, cx.s);
    let mut groups = 0;
    while y + group_h < pi.bottom() && groups < 3 {
        let g = Rect::new(pi.x + pad, y, (pi.w - 2 * pad).max(0), group_h);
        if detailed {
            let cover = Rect::new(
                g.x,
                g.y + px(2, cx.s),
                group_h - px(4, cx.s),
                group_h - px(4, cx.s),
            );
            c.fill(cover, t.line);
            let bar = Rect::new(cover.right() + pad, g.y + px(4, cx.s), g.w / 3, px(3, cx.s));
            c.fill(bar, t.text_secondary);
        } else {
            let bar = Rect::new(g.x, g.y + group_h / 2 - px(1, cx.s), g.w / 3, px(3, cx.s));
            c.fill(bar, t.text_secondary);
        }
        y += group_h;
        for _ in 0..4 {
            if y + row_h > pi.bottom() {
                break;
            }
            let line = Rect::new(
                pi.x + pad,
                y + row_h / 2 - 1,
                (pi.w - 2 * pad).max(0) * 2 / 3,
                px(2, cx.s).max(1),
            );
            c.fill(line, t.line);
            y += row_h;
        }
        groups += 1;
    }
}

/// Snapshot mode (`--dialog customize-layout`, Faz 20): the window for `spec`,
/// with the keyboard on the first panel row.
pub fn snapshot(gfx: &Gfx, t: &Tokens, scale: f32, spec: Spec) -> SysResult<BitmapTarget> {
    let (w, h) = (px(SIZE.0, scale), px(SIZE.1, scale));
    let mut buttons = Buttons::new(&button_labels(), Some(0));
    let l = compute_layout(gfx, (w, h), scale, &mut buttons);
    let p = Paint {
        l: &l,
        spec: spec.normalized(),
        hover: None,
        buttons: &buttons,
        focus: Some(Focus::Row(0)),
        size: (w, h),
        scale,
    };
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| paint(c, t, &p))?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;

    #[test]
    fn rows_choose_places_and_density() {
        let mut spec = Spec::default();
        assert_eq!(selected(&spec, 0), 1, "library: left top");
        assert_eq!(selected(&spec, 3), 4, "lyrics: right bottom");
        assert_eq!(selected(&spec, DENSITY_ROW), 1, "detailed");
        // Lyrics to the left top: the library takes the lyrics' old place.
        choose(&mut spec, 3, 1);
        assert_eq!(spec.panel_at(Slot::LeftTop), Some(Panel::Lyrics));
        assert_eq!(spec.panel_at(Slot::RightBottom), Some(Panel::Library));
        // Hidden.
        choose(&mut spec, 2, 0);
        assert!(!spec.contains(Panel::Properties));
        assert_eq!(selected(&spec, 2), 0);
        choose(&mut spec, DENSITY_ROW, 0);
        assert_eq!(spec.density, Density::Compact);
        // Out of range: nothing changes.
        let before = spec;
        choose(&mut spec, 1, PLACES);
        choose(&mut spec, DENSITY_ROW, 5);
        assert_eq!(spec, before);
        assert_eq!(entries(0), 5);
        assert_eq!(entries(DENSITY_ROW), 2);
    }

    #[test]
    fn the_filter_row_places_the_filter_panel() {
        let mut spec = Spec::default();
        let row = Panel::ALL
            .iter()
            .position(|p| *p == Panel::Filter)
            .expect("filter row");
        assert_eq!(row_label(row), t!("dialog.layout.filter"));
        assert_eq!(selected(&spec, row), 0, "hidden by default");
        // Into the library's place: the library is hidden.
        choose(&mut spec, row, 1);
        assert_eq!(spec.panel_at(Slot::LeftTop), Some(Panel::Filter));
        assert!(!spec.contains(Panel::Library));
        assert_eq!(selected(&spec, row), 1);
        // One row more per panel than the four of Faz 20.
        let extra = Panel::ALL.len() as i32 - 4;
        assert_eq!(SIZE.1, 420 + (BUTTON_H + ROW_GAP) * extra);
    }

    #[test]
    fn the_playlist_manager_row_is_the_last_panel_row() {
        let mut spec = Spec::default();
        let row = DENSITY_ROW - 1;
        assert_eq!(Panel::ALL.get(row), Some(&Panel::PlaylistManager));
        assert_eq!(row_label(row), t!("dialog.layout.playlist_manager"));
        assert_eq!(selected(&spec, row), 0, "hidden by default");
        // Right bottom: it takes the lyrics' place, the lyrics are hidden.
        choose(&mut spec, row, 4);
        assert_eq!(
            spec.panel_at(Slot::RightBottom),
            Some(Panel::PlaylistManager)
        );
        assert!(!spec.contains(Panel::Lyrics));
        assert_eq!(selected(&spec, row), 4);
        choose(&mut spec, row, 0);
        assert!(!spec.contains(Panel::PlaylistManager));
    }

    #[test]
    fn starting_points() {
        let spec = Spec {
            density: Density::Compact,
            ..Spec::default()
        };
        assert_eq!(preset(&spec, 0), Spec::classic());
        assert_eq!(preset(&spec, 1), Spec::advanced());
        let only = preset(&spec, 2);
        assert!(Panel::ALL.iter().all(|p| !only.contains(*p)));
        assert_eq!(only.density, Density::Compact);
    }

    #[test]
    fn visualization_panels_have_rows() {
        let mut spec = Spec::default();
        let row = Panel::ALL
            .iter()
            .position(|p| *p == Panel::Spectrum)
            .expect("spectrum row");
        assert_eq!(selected(&spec, row), 0, "hidden by default");
        // Into the left top: the library is hidden (it had no old place to take).
        choose(&mut spec, row, 1);
        assert_eq!(spec.panel_at(Slot::LeftTop), Some(Panel::Spectrum));
        assert!(!spec.contains(Panel::Library));
        // Each panel at most once: moved onto the album art, the two swap.
        choose(&mut spec, row, 3);
        assert_eq!(spec.panel_at(Slot::LeftTop), Some(Panel::Art));
        assert_eq!(spec.slot_of(Panel::Spectrum), Some(Slot::RightTop));
        assert_eq!(spec.panel_at(Slot::LeftBottom), Some(Panel::Properties));
        // The window grows by one row per panel; every row fits above the buttons.
        // Seven since Faz 20: the filter, the four visualization panels, the
        // album grid (Faz 35) and the playlist manager (Faz 40).
        assert_eq!(SIZE.1, 420 + 7 * (BUTTON_H + ROW_GAP));
        let (_com, gfx) = (crate::sys::com::ComGuard::mta(), Gfx::new().expect("gfx"));
        for s in [1.0, 1.5] {
            let mut buttons = Buttons::new(&button_labels(), Some(0));
            let (w, h) = (px(SIZE.0, s), px(SIZE.1, s));
            let l = compute_layout(&gfx, (w, h), s, &mut buttons);
            let ok = buttons_top(&buttons);
            assert!(
                l.presets[0].bottom() < ok,
                "{s}: {:?} vs {ok}",
                l.presets[0]
            );
            assert!(l.rows[DENSITY_ROW][1].right() <= w);
        }
    }

    /// Top of the OK / Cancel buttons.
    fn buttons_top(b: &Buttons) -> i32 {
        b.rects.iter().map(|r| r.y).min().unwrap_or(i32::MAX)
    }

    #[test]
    fn focus_order_covers_every_control() {
        let order = LayoutDialog::order();
        assert_eq!(order.len(), ROWS + 3 + 2);
        assert_eq!(order.first(), Some(&Focus::Row(0)));
        assert_eq!(order.last(), Some(&Focus::Button(1)));
    }

    #[test]
    fn texts_exist_in_both_languages() {
        for lang in [Lang::En, Lang::Tr] {
            crate::app::menus::in_lang(lang, || {
                let mut all: Vec<&str> = Panel::ALL.iter().map(|p| panel_label(*p)).collect();
                all.extend(place_labels());
                all.extend(density_labels());
                all.extend(preset_labels());
                all.extend([
                    t!("dialog.layout.title"),
                    t!("dialog.layout.rows"),
                    t!("dialog.layout.start_from"),
                    t!("dialog.layout.hint"),
                ]);
                for s in all {
                    assert!(!s.is_empty() && !s.starts_with("dialog."), "{s}");
                }
            });
        }
    }
}

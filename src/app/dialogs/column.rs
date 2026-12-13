//! Custom column window (Faz 19): a name, a template in the format language of
//! `playlist::titleformat`, an alignment and a live preview for a sample track
//! (the focused one). Opened from the column header menu (New custom column… /
//! Edit custom column…); OK adds or changes the column.

use super::{style_edit, Action, Buttons, DialogWin, Env};
use crate::geom::{px, Rect};
use crate::library::track::TrackInfo;
use crate::playlist::columns::{ColumnAlign, CustomColumnDef, NAME_MAX, TEMPLATE_MAX};
use crate::playlist::titleformat::{Format, Problem, ProblemKind};
use crate::sys::d2d::{Align, BitmapTarget, Canvas, Gfx};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::t;
use crate::ui::draw::Ctx;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, ButtonLook, BUTTON_H, EDIT_H};

const PAD: i32 = 12;
const LABEL_W: i32 = 72;
/// Client size at 96 DPI.
const SIZE: (i32, i32) = (520, 200);
/// Narrowest alignment button.
const SEG_MIN_W: i32 = 72;
const SEG_GAP: i32 = 4;
const NAME_ID: u16 = 260;
const TEMPLATE_ID: u16 = 261;
const EN_CHANGE: u16 = 0x0300;
const EN_SETFOCUS: u16 = 0x0100;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_LEFT: u32 = 0x25;
const VK_RIGHT: u32 = 0x27;

/// OK, Cancel; like the other texts read at layout and paint time (§18).
fn button_labels() -> [&'static str; 2] {
    [t!("common.ok"), t!("common.cancel")]
}

/// Name:, Template:, Alignment:, Preview:.
fn labels() -> [&'static str; 4] {
    [
        t!("dialog.column.name"),
        t!("dialog.column.template"),
        t!("dialog.column.align"),
        t!("dialog.column.preview"),
    ]
}

/// Left, Center, Right (in the order of [`ColumnAlign::ALL`]).
fn align_labels() -> [&'static str; 3] {
    [
        t!("dialog.column.left"),
        t!("dialog.column.center"),
        t!("dialog.column.right"),
    ]
}

/// Width of the label column: [`LABEL_W`], wider when a label (a longer
/// translation, §18) would not fit before its box.
fn label_w(gfx: &Gfx, s: f32) -> i32 {
    let base = px(LABEL_W, s);
    let font = crate::ui::draw::font(s, crate::ui::draw::W_REGULAR);
    let text = labels()
        .iter()
        .map(|l| gfx.measure(l, font))
        .fold(0.0f32, f32::max);
    if text <= (base - px(4, s)) as f32 {
        base
    } else {
        text.ceil() as i32 + px(8, s)
    }
}

/// The message for a template problem, in the interface language.
pub fn problem_text(p: &Problem) -> String {
    match &p.kind {
        ProblemKind::UnclosedBrace => t!("dialog.column.unclosed_brace").to_string(),
        ProblemKind::BadExpression => t!("dialog.column.bad_expression").to_string(),
        ProblemKind::UnknownFilter(name) => t!("dialog.column.unknown_filter", name = name),
        ProblemKind::StrayKeyword => t!("dialog.column.stray_keyword").to_string(),
        ProblemKind::UnclosedIf => t!("dialog.column.unclosed_if").to_string(),
        ProblemKind::UnbalancedBracket => t!("dialog.column.unbalanced_bracket").to_string(),
    }
}

/// The preview of `template` for `sample` and the message for its first
/// problem, if any.
pub fn check(template: &str, sample: &TrackInfo) -> (String, Option<String>) {
    let (format, problems) = Format::parse_checked(template);
    let preview = format.eval(&crate::ui::fmt::TrackFields(sample));
    (preview, problems.first().map(problem_text))
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Name,
    Template,
    Align,
    Button(usize),
}

#[derive(Clone, Copy, Debug, Default)]
struct Layout {
    name: Rect,
    template: Rect,
    problem: Rect,
    align: [Rect; 3],
    preview: Rect,
}

pub struct CustomColumnDialog {
    pub d: DialogWin,
    /// The column being edited; `None` for a new one.
    id: Option<u32>,
    sample: TrackInfo,
    name: Option<Edit>,
    template: Option<Edit>,
    align: ColumnAlign,
    preview: String,
    problem: Option<String>,
    buttons: Buttons,
    focus: Focus,
    /// Focus rectangles appear once the keyboard is used (as in Windows).
    cues: bool,
    /// Alignment button under the pointer.
    seg_hover: Option<usize>,
    l: Layout,
}

impl CustomColumnDialog {
    /// The window for a new column (`existing` `None`) or for changing one; the
    /// preview shows `sample`.
    pub fn open(
        owner: WindowId,
        env: &Env,
        existing: Option<&CustomColumnDef>,
        sample: TrackInfo,
    ) -> Option<CustomColumnDialog> {
        let title = title(existing.is_some());
        let d = DialogWin::create(owner, title, SIZE, SIZE, false, env.t)?;
        let mut dlg = CustomColumnDialog {
            d,
            id: existing.map(|c| c.id),
            sample,
            name: None,
            template: None,
            align: existing.map_or(ColumnAlign::Left, |c| c.align),
            preview: String::new(),
            problem: None,
            buttons: Buttons::new(&button_labels(), Some(0)),
            focus: Focus::Name,
            cues: false,
            seg_hover: None,
            l: Layout::default(),
        };
        dlg.layout(env);
        let s = dlg.d.scale;
        let boxes = [
            (
                NAME_ID,
                dlg.l.name,
                NAME_MAX,
                existing.map(|c| c.name.as_str()),
            ),
            (
                TEMPLATE_ID,
                dlg.l.template,
                TEMPLATE_MAX,
                existing.map(|c| c.template.as_str()),
            ),
        ];
        for (id, r, limit, text) in boxes {
            match Edit::create(dlg.d.win, id, controls::edit_child_rect(r, s), false, 12) {
                Ok(mut e) => {
                    style_edit(&mut e, dlg.d.win, env.t, s, env.t.control_bg);
                    e.set_limit(limit);
                    if let Some(text) = text {
                        e.set_text(text);
                    }
                    if id == NAME_ID {
                        e.set_cue(t!("dialog.column.name_cue"));
                        dlg.name = Some(e);
                    } else {
                        e.set_cue(t!("dialog.column.template_cue"));
                        dlg.template = Some(e);
                    }
                }
                Err(e) => crate::log_error!("custom column box: {e}"),
            }
        }
        dlg.update();
        dlg.d.win.show(window::Show::Normal);
        if let Some(e) = &dlg.name {
            e.select_all();
            e.focus();
        }
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    /// The column the window changes (`None`: a new one).
    pub fn column_id(&self) -> Option<u32> {
        self.id
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
        if let Some(e) = &self.name {
            e.focus();
        }
    }

    pub fn retheme(&mut self, env: &Env) {
        let s = self.d.scale;
        for e in [self.name.as_mut(), self.template.as_mut()]
            .into_iter()
            .flatten()
        {
            style_edit(e, self.d.win, env.t, s, env.t.control_bg);
        }
        self.d.retheme(env.t);
        self.relabel(env);
    }

    /// The interface language changed (§18): the native texts set at creation
    /// (window title, cue banners), the problem line and a new layout, since
    /// the label column and the buttons follow their texts. Also done by
    /// [`Self::retheme`].
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(title(self.id.is_some()));
        if let Some(e) = &self.name {
            e.set_cue(t!("dialog.column.name_cue"));
        }
        if let Some(e) = &self.template {
            e.set_cue(t!("dialog.column.template_cue"));
        }
        self.update();
        self.layout(env);
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        self.l = compute_layout(env.gfx, (self.d.w, self.d.h), s, &mut self.buttons);
        if let Some(e) = &self.name {
            e.set_rect(controls::edit_child_rect(self.l.name, s));
        }
        if let Some(e) = &self.template {
            e.set_rect(controls::edit_child_rect(self.l.template, s));
        }
    }

    fn texts(&self) -> (String, String) {
        (
            self.name.as_ref().map(|e| e.text()).unwrap_or_default(),
            self.template.as_ref().map(|e| e.text()).unwrap_or_default(),
        )
    }

    /// The preview and problem line; OK needs a name and a template.
    fn update(&mut self) -> bool {
        let (name, template) = self.texts();
        (self.preview, self.problem) = check(&template, &self.sample);
        let ok = !name.trim().is_empty() && !template.trim().is_empty();
        self.buttons.disabled = vec![!ok, false];
        if !ok && self.focus == Focus::Button(0) {
            self.focus = Focus::Name;
        }
        self.d.win.invalidate();
        ok
    }

    fn accept(&mut self, out: &mut Vec<Action>) {
        if !self.update() {
            return;
        }
        let (name, template) = self.texts();
        out.push(Action::SaveCustomColumn {
            id: self.id,
            name: name.trim().to_string(),
            template: template.trim().to_string(),
            align: self.align,
        });
        out.push(Action::Close);
    }

    fn press(&mut self, i: usize, out: &mut Vec<Action>) {
        match i {
            0 => self.accept(out),
            _ => out.push(Action::Close),
        }
    }

    fn set_align(&mut self, i: usize) {
        if let Some(&a) = ColumnAlign::ALL.get(i) {
            self.align = a;
            self.d.win.invalidate();
        }
    }

    fn set_focus(&mut self, f: Focus) {
        self.focus = f;
        match f {
            Focus::Name => {
                if let Some(e) = &self.name {
                    e.focus();
                }
            }
            Focus::Template => {
                if let Some(e) = &self.template {
                    e.focus();
                }
            }
            Focus::Align | Focus::Button(_) => self.d.win.focus(),
        }
        self.d.win.invalidate();
    }

    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let mut order = vec![Focus::Name, Focus::Template, Focus::Align];
        for i in 0..2 {
            if !self.buttons.disabled.get(i).copied().unwrap_or(false) {
                order.push(Focus::Button(i));
            }
        }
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

    fn align_index(&self) -> usize {
        ColumnAlign::ALL
            .iter()
            .position(|&a| a == self.align)
            .unwrap_or(0)
    }

    fn segment_at(&self, x: i32, y: i32) -> Option<usize> {
        self.l.align.iter().position(|r| r.contains(x, y))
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
                self.layout(env);
                None
            }
            Event::Command { id, code, .. } if id == NAME_ID || id == TEMPLATE_ID => {
                if code == EN_CHANGE {
                    self.update();
                } else if code == EN_SETFOCUS {
                    self.focus = if id == NAME_ID {
                        Focus::Name
                    } else {
                        Focus::Template
                    };
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::EditKey { vk, mods, .. } => match vk {
                VK_ESCAPE => {
                    out.push(Action::Close);
                    Some(0)
                }
                VK_RETURN => {
                    self.accept(out);
                    Some(0)
                }
                VK_TAB => {
                    self.next_focus(mods.shift);
                    Some(0)
                }
                _ => None,
            },
            Event::KeyDown { vk, mods, .. } => {
                match vk {
                    VK_ESCAPE => out.push(Action::Close),
                    VK_TAB => self.next_focus(mods.shift),
                    VK_LEFT | VK_RIGHT if self.focus == Focus::Align => {
                        self.cues = true;
                        let i = self.align_index();
                        let next = if vk == VK_LEFT {
                            i.saturating_sub(1)
                        } else {
                            (i + 1).min(ColumnAlign::ALL.len() - 1)
                        };
                        self.set_align(next);
                    }
                    VK_RETURN | VK_SPACE => match self.focus {
                        Focus::Button(i) => self.press(i, out),
                        _ if vk == VK_RETURN => self.accept(out),
                        _ => {}
                    },
                    _ => {}
                }
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                let seg = self.segment_at(x, y);
                let changed = self.buttons.hover_at(x, y) || seg != self.seg_hover;
                self.seg_hover = seg;
                if changed {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.buttons.hover = None;
                self.seg_hover = None;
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
                } else if let Some(i) = self.segment_at(x, y) {
                    self.set_align(i);
                    self.set_focus(Focus::Align);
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
        let name_focus = self.name.as_ref().is_some_and(|e| e.has_focus());
        let template_focus = self.template.as_ref().is_some_and(|e| e.has_focus());
        let window_focus = self.cues && self.d.win.has_focus();
        let button_focus = match self.focus {
            Focus::Button(i) if window_focus => Some(i),
            _ => None,
        };
        let align_focus = self.focus == Focus::Align && window_focus;
        let CustomColumnDialog {
            d,
            preview,
            problem,
            buttons,
            align,
            seg_hover,
            l,
            ..
        } = self;
        let p = Paint {
            l: *l,
            preview,
            problem: problem.as_deref(),
            align: *align,
            seg_hover: *seg_hover,
            buttons,
            name_focus,
            template_focus,
            align_focus,
            button_focus,
            texts: None,
            size: (d.w, d.h),
            scale: d.scale,
        };
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

/// "New custom column" or "Edit custom column".
fn title(editing: bool) -> &'static str {
    if editing {
        t!("dialog.column.edit_title")
    } else {
        t!("dialog.column.new_title")
    }
}

/// Places the boxes, the problem line, the alignment buttons, the preview and
/// the OK / Cancel row in a `w`×`h` client area.
fn compute_layout(gfx: &Gfx, (w, h): (i32, i32), s: f32, buttons: &mut Buttons) -> Layout {
    let pad = px(PAD, s);
    let x = pad + label_w(gfx, s);
    let ew = (w - x - pad).max(0);
    let name = Rect::new(x, pad, ew, px(EDIT_H, s));
    let template = Rect::new(x, name.bottom() + px(8, s), ew, px(EDIT_H, s));
    let problem = Rect::new(x, template.bottom() + px(3, s), ew, px(16, s));
    let bh = px(BUTTON_H, s);
    let seg_y = problem.bottom() + px(6, s);
    let seg_w = align_labels()
        .iter()
        .map(|l| controls::button_width(gfx, l, s))
        .max()
        .unwrap_or(0)
        .max(px(SEG_MIN_W, s));
    let mut align = [Rect::default(); 3];
    for (i, r) in align.iter_mut().enumerate() {
        *r = Rect::new(x + i as i32 * (seg_w + px(SEG_GAP, s)), seg_y, seg_w, bh);
    }
    let preview = Rect::new(x, seg_y + bh + px(8, s), ew, px(20, s));
    buttons.labels = button_labels().to_vec();
    buttons.layout(
        gfx,
        Rect::new(pad, h - pad - bh, (w - 2 * pad).max(0), bh),
        s,
    );
    Layout {
        name,
        template,
        problem,
        align,
        preview,
    }
}

/// Everything the window draws (shared by the window and snapshot mode).
struct Paint<'a> {
    l: Layout,
    preview: &'a str,
    problem: Option<&'a str>,
    align: ColumnAlign,
    seg_hover: Option<usize>,
    buttons: &'a Buttons,
    name_focus: bool,
    template_focus: bool,
    align_focus: bool,
    button_focus: Option<usize>,
    /// Snapshot mode has no native EDITs: (name, template) drawn in their place.
    texts: Option<(&'a str, &'a str)>,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    let pad = px(PAD, s);
    let l = &p.l;
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    let label = |r: Rect, text: &str| {
        cx.text(text, Rect::new(pad, r.y, r.x - pad, r.h), t.text);
    };
    let [name, template, align, preview] = labels();
    label(l.name, name);
    label(l.template, template);
    let first_seg = l.align[0];
    label(first_seg, align);
    label(l.preview, preview);
    controls::draw_edit_frame(&cx, l.name, p.name_focus);
    controls::draw_edit_frame(&cx, l.template, p.template_focus);
    if let Some((n, tpl)) = p.texts {
        for (text, r) in [(n, l.name), (tpl, l.template)] {
            let er = controls::edit_child_rect(r, s);
            cx.text(text, er.inset(0, 0, 0, px(3, s)), t.text);
        }
    }
    let hint = p.problem.unwrap_or(t!("dialog.column.hint"));
    cx.text(hint, l.problem, t.text_secondary);
    for (i, (r, text)) in l.align.iter().zip(align_labels()).enumerate() {
        let selected = ColumnAlign::ALL.get(i) == Some(&p.align);
        let look = ButtonLook {
            hover: p.seg_hover == Some(i) && !selected,
            pressed: selected,
            focused: selected && p.align_focus,
            default: false,
            disabled: false,
        };
        controls::draw_button(&cx, *r, text, look);
    }
    let style_align = match p.align {
        ColumnAlign::Left => Align::Left,
        ColumnAlign::Center => Align::Center,
        ColumnAlign::Right => Align::Right,
    };
    let preview_r = l.preview.inset(0, px(6, s), 0, px(6, s));
    c.fill(l.preview, t.surface);
    c.frame(l.preview, t.line, 1);
    if p.preview.trim().is_empty() {
        let style = cx.style(t.text_secondary).align(style_align);
        c.text(t!("dialog.column.empty_preview"), preview_r, &style);
    } else {
        let style = cx.style(t.text).align(style_align);
        c.text(p.preview, preview_r, &style);
    }
    p.buttons.draw(&cx, p.button_focus);
}

/// Snapshot mode (`--dialog custom-column`, Faz 19): the window with an example
/// column, previewed for `sample`.
pub fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    def: &CustomColumnDef,
    sample: &TrackInfo,
) -> SysResult<BitmapTarget> {
    let (w, h) = (px(SIZE.0, scale), px(SIZE.1, scale));
    let mut buttons = Buttons::new(&button_labels(), Some(0));
    let l = compute_layout(gfx, (w, h), scale, &mut buttons);
    let (preview, problem) = check(&def.template, sample);
    buttons.disabled = vec![
        def.name.trim().is_empty() || def.template.trim().is_empty(),
        false,
    ];
    let p = Paint {
        l,
        preview: &preview,
        problem: problem.as_deref(),
        align: def.align,
        seg_hover: None,
        buttons: &buttons,
        name_focus: false,
        template_focus: true,
        align_focus: false,
        button_focus: None,
        texts: Some((&def.name, &def.template)),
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

    fn sample() -> TrackInfo {
        TrackInfo {
            title: "Harbour Lights".into(),
            artist: "Northern Static".into(),
            album: "Low Tide Radio".into(),
            date: "2019-05-04".into(),
            track_no: 3,
            disc_no: 1,
            disc_total: 2,
            codec: "FLAC".into(),
            ..TrackInfo::default()
        }
    }

    #[test]
    fn check_previews_and_reports() {
        let (preview, problem) = check("{date:year} · {tracknumber:pad(2)}", &sample());
        assert_eq!(preview, "2019 · 03");
        assert_eq!(problem, None);
        let (preview, problem) = check("{if totaldiscs > 1}CD{discnumber} {end}{title}", &sample());
        assert_eq!(preview, "CD1 Harbour Lights");
        assert_eq!(problem, None);
        let (_, problem) = check("{title:shout}", &sample());
        assert!(problem.is_some());
    }

    #[test]
    fn problems_have_texts_in_both_languages() {
        let kinds = [
            ProblemKind::UnclosedBrace,
            ProblemKind::BadExpression,
            ProblemKind::UnknownFilter("shout".into()),
            ProblemKind::StrayKeyword,
            ProblemKind::UnclosedIf,
            ProblemKind::UnbalancedBracket,
        ];
        for lang in [Lang::En, Lang::Tr] {
            crate::app::menus::in_lang(lang, || {
                for kind in &kinds {
                    let text = problem_text(&Problem {
                        pos: 0,
                        kind: kind.clone(),
                    });
                    assert!(
                        !text.is_empty() && !text.contains("dialog.column"),
                        "{text}"
                    );
                    if let ProblemKind::UnknownFilter(_) = kind {
                        assert!(text.contains("shout"), "{text}");
                    }
                }
            });
        }
    }
}

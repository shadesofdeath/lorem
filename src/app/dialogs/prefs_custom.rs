//! Preferences › Display › Toolbar and › Menus (Faz 41), two pages listed
//! under Display. Toolbar: the items that can be added (separators and the
//! flexible space any number of times, the others once) and the toolbar's
//! items, Add · Remove · Move up · Move down · Reset between them, then
//! Large icons and Show text labels. Menus: the menu bar's menus and the
//! playlist row menu as a tree of checkboxes (an item cleared is hidden;
//! Preferences… and the way back here cannot be, nor a menu's last item)
//! and Show all. Both edit the working copy's `[toolbar]` / `[menus]`,
//! kept with OK / Apply like the settings pages.

use super::{Buttons, PrefsValues};
use crate::app::menu_custom::{self, Entry, Which};
use crate::config::settings::{MenuSettings, ToolbarSettings};
use crate::geom::{px, Rect};
use crate::i18n::{self, Lang};
use crate::sys::d2d::Gfx;
use crate::t;
use crate::ui::draw::{font, Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::icons;
use crate::ui::tools::{Tool, ToolbarConfig};
use crate::ui::widgets::controls::{self, CheckLook, BUTTON_H, CHECK_ROW};
use crate::ui::widgets::linelist::{LineList, Press, ROW_H};
use crate::ui::widgets::listview::draw_scrollbar;

const GAP: i32 = 6;
const PAD: i32 = 6;
/// Space between an item's icon and its name.
const ICON_GAP: i32 = 6;
/// A menu's items under its name.
const INDENT: i32 = 14;
/// The Menus page introduction takes at most this many lines.
const INTRO_LINES: usize = 2;
const VK_RETURN: u32 = 0x0D;
const VK_SPACE: u32 = 0x20;
const VK_INSERT: u32 = 0x2D;
const VK_DELETE: u32 = 0x2E;

/// The Toolbar page's buttons, in the order of [`toolbar_labels`].
pub const ADD: usize = 0;
pub const REMOVE: usize = 1;
pub const UP: usize = 2;
pub const DOWN: usize = 3;
pub const RESET: usize = 4;

/// Which of the two pages.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Which2 {
    Toolbar,
    Menus,
}

/// A control of the two pages that takes the keyboard focus.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CustomItem {
    /// Toolbar: the items that can be added.
    Available,
    /// Toolbar: the toolbar's items.
    Current,
    /// Toolbar: a button ([`ADD`] … [`RESET`]).
    Button(usize),
    Large,
    Labels,
    /// Menus: the tree.
    Tree,
    /// Menus: Show all.
    ShowAll,
}

fn toolbar_labels() -> Vec<&'static str> {
    vec![
        t!("prefs.toolbar.add"),
        t!("prefs.toolbar.remove"),
        t!("prefs.toolbar.up"),
        t!("prefs.toolbar.down"),
        t!("prefs.toolbar.reset"),
    ]
}

/// A row of the Menus tree.
#[derive(Copy, Clone, Debug)]
pub enum TreeRow {
    Menu(Which),
    Item(&'static Entry),
}

/// The tree's rows: each menu, then its items.
pub fn tree_rows() -> Vec<TreeRow> {
    let mut out = Vec::new();
    for (w, _) in menu_custom::MENUS {
        out.push(TreeRow::Menu(w));
        out.extend(menu_custom::entries(w).iter().map(TreeRow::Item));
    }
    out
}

/// The toolbar of the working copy.
fn config(v: &PrefsValues) -> ToolbarConfig {
    ToolbarConfig::from_settings(&v.settings.toolbar)
}

/// The items that can be added to `items`, in [`Tool::ALL`] order.
pub fn available(items: &[Tool]) -> Vec<Tool> {
    Tool::ALL
        .iter()
        .copied()
        .filter(|t| t.repeatable() || !items.contains(t))
        .collect()
}

fn is_hidden(v: &PrefsValues, id: &str) -> bool {
    v.settings.menus.hidden.iter().any(|h| h == id)
}

#[derive(Default)]
struct PageLayout {
    titles: [Rect; 2],
    large: Rect,
    labels: Rect,
    note: Rect,
    intro: Vec<(String, Rect)>,
}

/// The two pages' state: selections, scroll positions, hover (the values
/// are the window's working copy).
pub struct CustomizePage {
    avail: LineList,
    cur: LineList,
    buttons: Buttons,
    hover_check: Option<CustomItem>,
    tree: LineList,
    rows: Vec<TreeRow>,
    show_all: Buttons,
    l: PageLayout,
    scale: f32,
}

impl Default for CustomizePage {
    fn default() -> Self {
        CustomizePage::new()
    }
}

impl CustomizePage {
    pub fn new() -> CustomizePage {
        let rows = tree_rows();
        let mut tree = LineList::new(None);
        tree.set_len(rows.len());
        CustomizePage {
            avail: LineList::new(None),
            cur: LineList::new(None),
            buttons: Buttons::new(&toolbar_labels(), None),
            hover_check: None,
            tree,
            rows,
            show_all: Buttons::new(&[t!("prefs.menus.reset")], None),
            l: PageLayout::default(),
            scale: 1.0,
        }
    }

    /// The values changed (an edit, Apply, new values from the application):
    /// the lists' lengths and the buttons follow.
    pub fn sync(&mut self, v: &PrefsValues) {
        let items = config(v).items;
        self.cur.set_len(items.len());
        self.avail.set_len(available(&items).len());
        let sel = self.cur.selected;
        let d = &mut self.buttons.disabled;
        *d = vec![
            self.avail.selected.is_none(),
            sel.is_none(),
            sel.is_none_or(|i| i == 0),
            sel.is_none_or(|i| i + 1 >= items.len()),
            v.settings.toolbar == ToolbarSettings::default(),
        ];
        self.show_all.disabled = vec![v.settings.menus == MenuSettings::default()];
    }

    /// The interface language changed: the buttons' labels.
    pub fn relabel(&mut self) {
        self.buttons.labels = toolbar_labels();
        self.show_all.labels = vec![t!("prefs.menus.reset")];
    }

    /// Lays both pages out in `area`.
    pub fn layout(&mut self, gfx: &Gfx, area: Rect, s: f32) {
        self.scale = s;
        self.relabel();
        let gap = px(GAP, s);
        let row = px(ROW_H, s);
        let bh = px(BUTTON_H, s);
        let check = px(CHECK_ROW, s);
        // Toolbar: the two lists with the buttons between them.
        let bw = self
            .buttons
            .labels
            .iter()
            .map(|l| controls::button_width(gfx, l, s))
            .max()
            .unwrap_or(0);
        let list_w = ((area.w - bw - 2 * gap) / 2).max(0);
        let top = area.y + row + px(2, s);
        let bottom = area.bottom() - 2 * check - row - gap;
        let list_h = (bottom - top).max(0);
        let left = Rect::new(area.x, top, list_w, list_h);
        let mid_x = left.right() + gap;
        let right = Rect::new(mid_x + bw + gap, top, list_w, list_h);
        self.avail.set_rect(left, s);
        self.cur.set_rect(right, s);
        let at = |i: i32, extra: i32| Rect::new(mid_x, top + i * (bh + gap) + extra, bw, bh);
        self.buttons.rects = vec![
            at(0, 0),
            at(1, 0),
            at(2, 2 * gap),
            at(3, 2 * gap),
            Rect::new(mid_x, (left.bottom() - bh).max(top), bw, bh),
        ];
        let y = left.bottom() + gap;
        self.l.titles = [
            Rect::new(left.x, area.y, list_w, row),
            Rect::new(right.x, area.y, list_w, row),
        ];
        self.l.large = Rect::new(area.x, y, area.w, check);
        self.l.labels = Rect::new(area.x, y + check, area.w, check);
        self.l.note = Rect::new(area.x, y + 2 * check, area.w, row);
        // Menus: the introduction, the tree, Show all.
        let measure = |t: &str| gfx.measure(t, font(s, W_REGULAR)).ceil() as i32;
        let mut intro = super::about::wrap(t!("prefs.menus.intro"), area.w, measure);
        intro.truncate(INTRO_LINES);
        let mut iy = area.y;
        self.l.intro = intro
            .into_iter()
            .map(|line| {
                let r = Rect::new(area.x, iy, area.w, row);
                iy += row;
                (line, r)
            })
            .collect();
        let by = area.bottom() - bh;
        let tree_y = iy + gap;
        self.tree.set_rect(
            Rect::new(area.x, tree_y, area.w, (by - gap - tree_y).max(0)),
            s,
        );
        let sw = controls::button_width(gfx, t!("prefs.menus.reset"), s);
        self.show_all.rects = vec![Rect::new(area.x, by, sw, bh)];
    }

    pub fn focus_order(&self, page: Which2) -> Vec<CustomItem> {
        match page {
            Which2::Toolbar => {
                let mut order = vec![CustomItem::Available];
                for i in 0..self.buttons.labels.len() {
                    if !self.buttons.disabled.get(i).copied().unwrap_or(false) {
                        order.push(CustomItem::Button(i));
                    }
                }
                order.extend([CustomItem::Current, CustomItem::Large, CustomItem::Labels]);
                order
            }
            Which2::Menus => {
                let mut order = vec![CustomItem::Tree];
                if !self.show_all.disabled.first().copied().unwrap_or(false) {
                    order.push(CustomItem::ShowAll);
                }
                order
            }
        }
    }

    // ----- editing ---------------------------------------------------------

    /// Writes `items` into the working copy and selects `select` in the
    /// toolbar's list.
    fn set_items(&mut self, v: &mut PrefsValues, items: Vec<Tool>, select: Option<usize>) {
        let mut c = config(v);
        c.items = items;
        v.settings.toolbar = c.to_settings();
        self.sync(v);
        if let Some(i) = select {
            self.cur.select(i);
        }
        self.sync(v);
    }

    /// Add: the selected available item after the toolbar's selected item
    /// (at the end without one).
    pub fn add(&mut self, v: &mut PrefsValues) -> bool {
        let mut items = config(v).items;
        let Some(tool) = self
            .avail
            .selected
            .and_then(|i| available(&items).get(i).copied())
        else {
            return false;
        };
        let at = self
            .cur
            .selected
            .map_or(items.len(), |i| (i + 1).min(items.len()));
        items.insert(at, tool);
        self.set_items(v, items, Some(at));
        true
    }

    /// Remove: the toolbar's selected item (back to the available ones).
    pub fn remove(&mut self, v: &mut PrefsValues) -> bool {
        let mut items = config(v).items;
        let Some(i) = self.cur.selected.filter(|&i| i < items.len()) else {
            return false;
        };
        items.remove(i);
        let sel = (!items.is_empty()).then(|| i.min(items.len() - 1));
        if sel.is_none() {
            self.cur.selected = None;
        }
        self.set_items(v, items, sel);
        true
    }

    /// Move up (`-1`) / down (`1`): the toolbar's selected item.
    pub fn shift(&mut self, v: &mut PrefsValues, dir: i32) -> bool {
        let mut items = config(v).items;
        let Some(i) = self.cur.selected.filter(|&i| i < items.len()) else {
            return false;
        };
        let j = i as i32 + dir;
        if j < 0 || j as usize >= items.len() {
            return false;
        }
        items.swap(i, j as usize);
        self.set_items(v, items, Some(j as usize));
        true
    }

    /// Reset: the default toolbar, small icons, no labels.
    pub fn reset(&mut self, v: &mut PrefsValues) -> bool {
        if v.settings.toolbar == ToolbarSettings::default() {
            return false;
        }
        v.settings.toolbar = ToolbarSettings::default();
        self.cur.selected = None;
        self.sync(v);
        true
    }

    fn toggle_large(&mut self, v: &mut PrefsValues) -> bool {
        let mut c = config(v);
        c.large = !c.large;
        v.settings.toolbar = c.to_settings();
        self.sync(v);
        true
    }

    fn toggle_labels(&mut self, v: &mut PrefsValues) -> bool {
        let mut c = config(v);
        c.labels = !c.labels;
        v.settings.toolbar = c.to_settings();
        self.sync(v);
        true
    }

    /// Whether the tree's row `r` can be switched now.
    fn row_enabled(&self, r: usize, v: &PrefsValues) -> bool {
        match self.rows.get(r) {
            Some(TreeRow::Item(e)) => menu_custom::can_hide(e.id, &v.settings.menus.hidden),
            _ => false,
        }
    }

    /// The tree's row `r` shown / hidden.
    pub fn toggle_row(&mut self, r: usize, v: &mut PrefsValues) -> bool {
        if !self.row_enabled(r, v) {
            return false;
        }
        let Some(TreeRow::Item(e)) = self.rows.get(r).copied() else {
            return false;
        };
        let mut hidden = v.settings.menus.hidden.clone();
        if is_hidden(v, e.id) {
            hidden.retain(|h| h != e.id);
        } else {
            hidden.push(e.id.to_string());
        }
        // In menu order, so the file reads like the menus.
        let order: Vec<&str> = self
            .rows
            .iter()
            .filter_map(|r| match r {
                TreeRow::Item(e) => Some(e.id),
                TreeRow::Menu(_) => None,
            })
            .collect();
        hidden.sort_by_key(|h| order.iter().position(|o| o == h));
        v.settings.menus.hidden = hidden;
        self.sync(v);
        true
    }

    /// Show all: no item hidden.
    pub fn show_all(&mut self, v: &mut PrefsValues) -> bool {
        if v.settings.menus.hidden.is_empty() {
            return false;
        }
        v.settings.menus = MenuSettings::default();
        self.sync(v);
        true
    }

    /// Space / Enter on a button or a checkbox: whether the values changed.
    pub fn press(&mut self, item: CustomItem, v: &mut PrefsValues) -> bool {
        match item {
            CustomItem::Button(ADD) => self.add(v),
            CustomItem::Button(REMOVE) => self.remove(v),
            CustomItem::Button(UP) => self.shift(v, -1),
            CustomItem::Button(DOWN) => self.shift(v, 1),
            CustomItem::Button(_) => self.reset(v),
            CustomItem::Large => self.toggle_large(v),
            CustomItem::Labels => self.toggle_labels(v),
            CustomItem::ShowAll => self.show_all(v),
            CustomItem::Tree => match self.tree.selected {
                Some(r) => self.toggle_row(r, v),
                None => false,
            },
            CustomItem::Available => self.add(v),
            CustomItem::Current => false,
        }
    }

    /// A key on `item`: `Some(changed)` when the page used it.
    pub fn key(&mut self, item: CustomItem, vk: u32, v: &mut PrefsValues) -> Option<bool> {
        match (item, vk) {
            (CustomItem::Available, VK_RETURN | VK_INSERT) => Some(self.add(v)),
            (CustomItem::Current, VK_DELETE) => Some(self.remove(v)),
            (CustomItem::Tree, VK_SPACE) => Some(self.press(item, v)),
            (CustomItem::Available, _) => self.avail.key(vk).then(|| {
                self.sync(v);
                false
            }),
            (CustomItem::Current, _) => self.cur.key(vk).then(|| {
                self.sync(v);
                false
            }),
            (CustomItem::Tree, _) => self.tree.key(vk).then_some(false),
            (_, VK_SPACE | VK_RETURN) => Some(self.press(item, v)),
            _ => None,
        }
    }

    pub fn wheel(&mut self, page: Which2, delta: i32, lines: u32, x: i32, y: i32) {
        match page {
            Which2::Toolbar if self.cur.rect.contains(x, y) => self.cur.wheel(delta, lines),
            Which2::Toolbar => self.avail.wheel(delta, lines),
            Which2::Menus => self.tree.wheel(delta, lines),
        }
    }

    /// Hover: true when the page must be repainted.
    pub fn hover_at(&mut self, page: Which2, x: i32, y: i32) -> bool {
        match page {
            Which2::Toolbar => {
                let check = if self.l.large.contains(x, y) {
                    Some(CustomItem::Large)
                } else if self.l.labels.contains(x, y) {
                    Some(CustomItem::Labels)
                } else {
                    None
                };
                let changed = std::mem::replace(&mut self.hover_check, check) != check;
                let a = self.avail.mouse_move(x, y);
                let c = self.cur.mouse_move(x, y);
                self.buttons.hover_at(x, y) | a | c | changed
            }
            Which2::Menus => {
                let t = self.tree.mouse_move(x, y);
                self.show_all.hover_at(x, y) | t
            }
        }
    }

    pub fn leave(&mut self) {
        self.avail.mouse_leave();
        self.cur.mouse_leave();
        self.tree.mouse_leave();
        self.buttons.hover = None;
        self.show_all.hover = None;
        self.hover_check = None;
    }

    /// A press: the control it is on, whether the mouse is captured and
    /// whether the values changed (a double click adds or removes an item,
    /// a click on a menu item switches it).
    pub fn mouse_down(
        &mut self,
        page: Which2,
        x: i32,
        y: i32,
        double: bool,
        v: &mut PrefsValues,
    ) -> Option<(CustomItem, bool, bool)> {
        match page {
            Which2::Toolbar => {
                if let Some(i) = self.buttons.at(x, y) {
                    self.buttons.pressed = Some(i);
                    self.buttons.hover = Some(i);
                    return Some((CustomItem::Button(i), true, false));
                }
                if self.l.large.contains(x, y) {
                    return Some((CustomItem::Large, false, self.toggle_large(v)));
                }
                if self.l.labels.contains(x, y) {
                    return Some((CustomItem::Labels, false, self.toggle_labels(v)));
                }
                for (item, list) in [(CustomItem::Available, 0), (CustomItem::Current, 1)] {
                    let l = if list == 0 {
                        &mut self.avail
                    } else {
                        &mut self.cur
                    };
                    match l.mouse_down(x, y) {
                        Press::Outside => continue,
                        Press::Thumb => return Some((item, true, false)),
                        Press::Row(_) if double => {
                            let changed = if list == 0 {
                                self.add(v)
                            } else {
                                self.remove(v)
                            };
                            return Some((item, false, changed));
                        }
                        _ => {
                            self.sync(v);
                            return Some((item, false, false));
                        }
                    }
                }
                None
            }
            Which2::Menus => {
                if let Some(i) = self.show_all.at(x, y) {
                    self.show_all.pressed = Some(i);
                    self.show_all.hover = Some(i);
                    return Some((CustomItem::ShowAll, true, false));
                }
                match self.tree.mouse_down(x, y) {
                    Press::Outside => None,
                    Press::Thumb => Some((CustomItem::Tree, true, false)),
                    Press::Row(r) => Some((CustomItem::Tree, false, self.toggle_row(r, v))),
                    _ => Some((CustomItem::Tree, false, false)),
                }
            }
        }
    }

    /// A release: whether the values changed (a button was clicked).
    pub fn mouse_up(&mut self, x: i32, y: i32, v: &mut PrefsValues) -> bool {
        self.avail.mouse_up();
        self.cur.mouse_up();
        self.tree.mouse_up();
        if let Some(i) = self.buttons.release(x, y) {
            return self.press(CustomItem::Button(i), v);
        }
        if self.show_all.release(x, y).is_some() {
            return self.show_all(v);
        }
        false
    }

    pub fn cancel_press(&mut self) {
        self.avail.mouse_up();
        self.cur.mouse_up();
        self.tree.mouse_up();
        self.buttons.pressed = None;
        self.show_all.pressed = None;
    }

    // ----- painting --------------------------------------------------------

    /// Draws `page`. `focus`: the control with the keyboard focus; `cues`:
    /// focus rectangles shown; `active`: the window has the keyboard.
    pub fn paint(
        &self,
        cx: &Ctx,
        page: Which2,
        focus: Option<CustomItem>,
        cues: bool,
        active: bool,
        v: &PrefsValues,
    ) {
        match page {
            Which2::Toolbar => self.paint_toolbar(cx, focus, cues, active, v),
            Which2::Menus => self.paint_menus(cx, focus, cues, active, v),
        }
    }

    fn paint_toolbar(
        &self,
        cx: &Ctx,
        focus: Option<CustomItem>,
        cues: bool,
        active: bool,
        v: &PrefsValues,
    ) {
        let t = cx.t;
        let c = config(v);
        let avail = available(&c.items);
        cx.c.text(
            t!("prefs.toolbar.available"),
            self.l.titles[0],
            &cx.style_w(t.text, W_SEMIBOLD),
        );
        cx.c.text(
            t!("prefs.toolbar.current"),
            self.l.titles[1],
            &cx.style_w(t.text, W_SEMIBOLD),
        );
        let lists = [
            (&self.avail, &avail, CustomItem::Available),
            (&self.cur, &c.items, CustomItem::Current),
        ];
        for (list, items, item) in lists {
            let focused = active && focus == Some(item);
            paint_list(cx, list, focused, cues, |i| items.get(i).copied());
        }
        let bf = match focus {
            Some(CustomItem::Button(i)) if cues => Some(i),
            _ => None,
        };
        self.buttons.draw(cx, bf);
        for (rect, label, on, item) in [
            (
                self.l.large,
                t!("prefs.toolbar.large"),
                c.large,
                CustomItem::Large,
            ),
            (
                self.l.labels,
                t!("prefs.toolbar.labels"),
                c.labels,
                CustomItem::Labels,
            ),
        ] {
            controls::draw_checkbox(
                cx,
                rect,
                label,
                CheckLook {
                    checked: on,
                    hover: self.hover_check == Some(item),
                    focused: cues && focus == Some(item),
                    disabled: false,
                },
            );
        }
        cx.text(t!("prefs.toolbar.note"), self.l.note, t.text_secondary);
    }

    fn paint_menus(
        &self,
        cx: &Ctx,
        focus: Option<CustomItem>,
        cues: bool,
        active: bool,
        v: &PrefsValues,
    ) {
        let (c, t, s) = (cx.c, cx.t, cx.s);
        let lang = i18n::lang();
        for (line, r) in &self.l.intro {
            cx.text(line, *r, t.text_secondary);
        }
        let focused = active && focus == Some(CustomItem::Tree);
        let rect = self.tree.rect;
        c.fill(rect, t.surface);
        c.frame(rect, if focused { t.accent } else { t.line }, 1);
        let rows = self.tree.rows_rect();
        c.push_clip(rows);
        let pad = px(PAD, s);
        for (i, r) in self.tree.visible() {
            let Some(row) = self.rows.get(i) else {
                continue;
            };
            let selected = self.tree.selected == Some(i);
            let bg = match (selected, row) {
                (true, _) if focused => Some(t.selection_inactive),
                _ if self.tree.hover == Some(i) => Some(t.hover_row),
                (_, TreeRow::Menu(_)) => Some(t.group_bg),
                _ => None,
            };
            if let Some(bg) = bg {
                c.fill(r, bg);
            }
            match row {
                TreeRow::Menu(w) => {
                    let name = menu_custom::menu_name(lang, *w);
                    let inner = Rect::new(r.x + pad, r.y, (r.w - 2 * pad).max(0), r.h);
                    c.text(&name, inner, &cx.style_w(t.text, W_SEMIBOLD));
                }
                TreeRow::Item(e) => {
                    let x = r.x + pad + px(INDENT, s);
                    let enabled = self.row_enabled(i, v);
                    let shown = !is_hidden(v, e.id);
                    let label = menu_custom::label(lang, e);
                    let rr = Rect::new(x, r.y, (r.right() - x - pad).max(0), r.h);
                    let hit = controls::draw_checkbox(
                        cx,
                        rr,
                        &label,
                        CheckLook {
                            checked: shown,
                            hover: self.tree.hover == Some(i) && enabled,
                            focused: false,
                            disabled: !enabled,
                        },
                    );
                    if e.key == menu_custom::Key::Sub {
                        let size = cx.px(16);
                        let ix = hit.right() + px(2, s);
                        let color = if enabled { t.icon } else { t.icon_disabled };
                        cx.icon(icons::CHEVRON_RIGHT, Rect::new(ix, r.y, size, r.h), color);
                    }
                }
            }
        }
        c.pop_clip();
        if let Some(sb) = self.tree.scrollbar_rect() {
            draw_scrollbar(cx, sb, self.tree.thumb(), self.tree.sb_state);
        }
        if cues && focused {
            c.dotted_frame(rows, t.text);
        }
        let bf = (cues && focus == Some(CustomItem::ShowAll)).then_some(0);
        self.show_all.draw(cx, bf);
    }

    // ----- tests and snapshots ---------------------------------------------

    /// Selects row `i` of the available items (`list` 0) or of the toolbar's
    /// items (`list` 1), or of the Menus tree (`list` 2).
    pub fn select(&mut self, list: usize, i: usize, v: &PrefsValues) {
        match list {
            0 => self.avail.select(i),
            1 => self.cur.select(i),
            _ => self.tree.select(i),
        }
        self.sync(v);
    }

    /// The selected rows: (available, toolbar, tree).
    pub fn selection(&self) -> (Option<usize>, Option<usize>, Option<usize>) {
        (self.avail.selected, self.cur.selected, self.tree.selected)
    }

    /// The Toolbar page's buttons' rectangles and disabled flags.
    pub fn buttons(&self) -> (&[Rect], &[bool]) {
        (&self.buttons.rects, &self.buttons.disabled)
    }

    /// The tree's rows and the rectangle of row `i` when it is in view.
    pub fn tree_row_rect(&self, i: usize) -> Option<Rect> {
        self.tree
            .visible()
            .into_iter()
            .find(|(r, _)| *r == i)
            .map(|(_, r)| r)
    }

    pub fn rows(&self) -> &[TreeRow] {
        &self.rows
    }
}

/// One of the Toolbar page's lists: each row an item's icon and name.
fn paint_list(
    cx: &Ctx,
    list: &LineList,
    focused: bool,
    cues: bool,
    item: impl Fn(usize) -> Option<Tool>,
) {
    let (c, t, s) = (cx.c, cx.t, cx.s);
    let rect = list.rect;
    c.fill(rect, t.surface);
    c.frame(rect, if focused { t.accent } else { t.line }, 1);
    let rows = list.rows_rect();
    c.push_clip(rows);
    let pad = px(PAD, s);
    let icon = px(16, s);
    for (i, r) in list.visible() {
        let Some(tool) = item(i) else {
            continue;
        };
        let selected = list.selected == Some(i);
        let bg = match selected {
            true if focused => Some(t.selection),
            true => Some(t.selection_inactive),
            false if list.hover == Some(i) => Some(t.hover_row),
            false => None,
        };
        if let Some(bg) = bg {
            c.fill(r, bg);
        }
        let on = selected && focused;
        let (text, ic) = if on {
            (t.selection_text, t.selection_text)
        } else {
            (t.text, t.icon)
        };
        cx.icon(tool.icon(), Rect::new(r.x + pad, r.y, icon, r.h), ic);
        let tx = r.x + pad + icon + px(ICON_GAP, s);
        cx.text(
            tool.label(),
            Rect::new(tx, r.y, (r.right() - tx - pad).max(0), r.h),
            text,
        );
    }
    c.pop_clip();
    if let Some(sb) = list.scrollbar_rect() {
        draw_scrollbar(cx, sb, list.thumb(), list.sb_state);
    }
    if cues && focused {
        c.dotted_frame(rows, t.text);
    }
}

/// Every name on the two pages fits the smallest window in `lang` at
/// `s` (tests): the lists' rows, the buttons between them, the checkboxes.
pub fn fits(gfx: &Gfx, lang: Lang, s: f32, content: Rect) -> Result<(), String> {
    let m = |t: &str, w: u16| gfx.measure(t, font(s, w)).ceil() as i32;
    let mut errors = Vec::new();
    let labels = [
        "prefs.toolbar.add",
        "prefs.toolbar.remove",
        "prefs.toolbar.up",
        "prefs.toolbar.down",
        "prefs.toolbar.reset",
    ]
    .map(|k| i18n::text_in(lang, k));
    let bw = labels
        .iter()
        .map(|l| controls::button_width(gfx, l, s))
        .max()
        .unwrap_or(0);
    let gap = px(GAP, s);
    let list_w = (content.w - bw - 2 * gap) / 2;
    let room = list_w - 2 - 2 * px(PAD, s) - px(16, s) - px(ICON_GAP, s);
    for tool in Tool::ALL {
        let name = tool.label_in(lang);
        if m(name, W_REGULAR) > room {
            errors.push(format!("{name} ({} > {room})", m(name, W_REGULAR)));
        }
    }
    for k in ["prefs.toolbar.available", "prefs.toolbar.current"] {
        let text = i18n::text_in(lang, k);
        if m(text, W_SEMIBOLD) > list_w {
            errors.push(text.to_string());
        }
    }
    for k in [
        "prefs.toolbar.note",
        "prefs.toolbar.large",
        "prefs.toolbar.labels",
    ] {
        let text = i18n::text_in(lang, k);
        if m(text, W_REGULAR) + px(controls::CHECK_BOX + 6, s) > content.w {
            errors.push(text.to_string());
        }
    }
    // Menu items in the tree (indented, with the submenu arrow).
    let item_room = content.w
        - 2
        - 2 * px(PAD, s)
        - px(INDENT, s)
        - px(controls::CHECK_BOX + 6, s)
        - px(18, s)
        - px(crate::ui::layout_a::SCROLLBAR, s);
    for row in tree_rows() {
        if let TreeRow::Item(e) = row {
            let label = menu_custom::label(lang, e);
            if m(&label, W_REGULAR) > item_room {
                errors.push(label);
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(format!("{lang:?} at {s}: {}", errors.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::settings::IconSize;

    fn values() -> PrefsValues {
        super::super::prefs_form::default_values()
    }

    fn page(v: &PrefsValues) -> CustomizePage {
        let mut p = CustomizePage::new();
        p.sync(v);
        p
    }

    #[test]
    fn add_remove_move_and_reset_edit_the_toolbar() {
        let mut v = values();
        let mut p = page(&v);
        // Nothing selected: Add, Remove, Move up / down disabled; Reset too.
        assert_eq!(p.buttons().1, [true, true, true, true, true]);
        // Mute after Pause.
        let avail = available(&config(&v).items);
        let mute = avail.iter().position(|t| *t == Tool::Mute).expect("mute");
        p.select(0, mute, &v);
        p.select(1, 2, &v);
        assert!(p.press(CustomItem::Button(ADD), &mut v));
        let items = config(&v).items;
        assert_eq!(items[3], Tool::Mute);
        assert_eq!(p.selection().1, Some(3));
        assert!(!available(&items).contains(&Tool::Mute));
        // Separators stay available.
        assert!(available(&items).contains(&Tool::Separator));
        assert_eq!(
            v.settings.toolbar.items.as_ref().map(|i| i[3].as_str()),
            Some("mute")
        );
        // Up twice, down once.
        assert!(p.press(CustomItem::Button(UP), &mut v));
        assert!(p.press(CustomItem::Button(UP), &mut v));
        assert!(p.press(CustomItem::Button(DOWN), &mut v));
        assert_eq!(config(&v).items[2], Tool::Mute);
        // The first item cannot move up.
        p.select(1, 0, &v);
        assert!(p.buttons().1[UP]);
        assert!(!p.press(CustomItem::Button(UP), &mut v));
        // Remove the seekbar: the toolbar has no seekbar now.
        let seek = config(&v).items.iter().position(|t| *t == Tool::Seekbar);
        p.select(1, seek.expect("seekbar"), &v);
        assert!(p.press(CustomItem::Button(REMOVE), &mut v));
        assert!(!config(&v).items.contains(&Tool::Seekbar));
        // Large icons and labels.
        assert!(p.press(CustomItem::Large, &mut v));
        assert!(p.press(CustomItem::Labels, &mut v));
        assert_eq!(v.settings.toolbar.icon_size, IconSize::Large);
        assert!(v.settings.toolbar.labels);
        // Reset: the defaults, nothing written.
        assert!(!p.buttons().1[RESET]);
        assert!(p.press(CustomItem::Button(RESET), &mut v));
        assert_eq!(v.settings.toolbar, ToolbarSettings::default());
        assert!(p.buttons().1[RESET]);
        // The default list again is not written either.
        let mut w = values();
        let mut q = page(&w);
        q.select(1, 0, &w);
        assert!(q.press(CustomItem::Button(DOWN), &mut w));
        assert!(w.settings.toolbar.items.is_some());
        assert!(q.press(CustomItem::Button(UP), &mut w));
        assert_eq!(w.settings.toolbar, ToolbarSettings::default());
    }

    #[test]
    fn keys_add_and_remove() {
        let mut v = values();
        let mut p = page(&v);
        p.select(0, 0, &v);
        // Enter on the available list adds a separator at the end.
        assert_eq!(p.key(CustomItem::Available, VK_RETURN, &mut v), Some(true));
        let items = config(&v).items;
        assert_eq!(items.len(), 13);
        assert_eq!(items[12], Tool::Separator);
        assert_eq!(p.key(CustomItem::Current, VK_DELETE, &mut v), Some(true));
        assert_eq!(v.settings.toolbar, ToolbarSettings::default());
        assert_eq!(p.key(CustomItem::Current, 0x26, &mut v), Some(false));
        assert_eq!(p.key(CustomItem::Large, VK_SPACE, &mut v), Some(true));
        assert_eq!(v.settings.toolbar.icon_size, IconSize::Large);
        assert_eq!(p.key(CustomItem::Large, 0x41, &mut v), None);
    }

    #[test]
    fn the_tree_hides_items_but_never_protected_or_last_ones() {
        let mut v = values();
        let mut p = page(&v);
        let row = |id: &str| {
            p.rows()
                .iter()
                .position(|r| matches!(r, TreeRow::Item(e) if e.id == id))
                .expect("row")
        };
        let (exit, prefs, about, updates) = (
            row("file.exit"),
            row("file.preferences"),
            row("help.about"),
            row("help.check_updates"),
        );
        // A menu's own row does nothing.
        assert!(!p.toggle_row(0, &mut v));
        assert!(p.toggle_row(exit, &mut v));
        assert_eq!(v.settings.menus.hidden, ["file.exit"]);
        assert!(!p.toggle_row(prefs, &mut v));
        assert!(p.toggle_row(about, &mut v));
        assert!(!p.toggle_row(updates, &mut v), "the last item of Help");
        // In menu order.
        assert_eq!(v.settings.menus.hidden, ["file.exit", "help.about"]);
        assert!(p.toggle_row(exit, &mut v));
        assert_eq!(v.settings.menus.hidden, ["help.about"]);
        p.select(2, about, &v);
        assert_eq!(p.key(CustomItem::Tree, VK_SPACE, &mut v), Some(true));
        assert!(v.settings.menus.hidden.is_empty());
        assert!(p.toggle_row(exit, &mut v));
        assert!(p.press(CustomItem::ShowAll, &mut v));
        assert_eq!(v.settings.menus, MenuSettings::default());
        assert!(!p.press(CustomItem::ShowAll, &mut v));
        // Every menu row comes before its items.
        assert!(matches!(p.rows()[0], TreeRow::Menu(Which::Bar(0))));
        assert_eq!(
            p.rows()
                .iter()
                .filter(|r| matches!(r, TreeRow::Menu(_)))
                .count(),
            7
        );
    }
}

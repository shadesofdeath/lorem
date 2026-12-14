//! Preferences › Display › Colors and Fonts (Faz 42): the colour scheme of
//! each theme and the fonts.
//!
//! Colours: a Light | Dark switch picks the theme edited; the scheme combo
//! (Default, the built-in schemes of that theme, "Custom") copies a scheme
//! into the overrides; twelve swatches open a colour picker (hue and
//! saturation square, lightness bar, `#RRGGBB` field, Reset); a × next to an
//! overridden swatch takes it back to the theme's colour; Reset all, Import…
//! and Export… (a small `.toml` file). A note warns when text falls under
//! 4.5:1 on its background (nothing is blocked).
//!
//! Fonts: the interface family and size (90–130 %), the playlist family and
//! size, the lyrics family and the format-string boxes' family; the family
//! lists are the installed families (DirectWrite), filtered by typing.
//!
//! Everything edits `[appearance]` of the working copy (kept with OK /
//! Apply); every change is previewed in all windows at once
//! ([`Change::Changed`] → `PrefsCmd::PreviewAppearance`) and Cancel restores
//! the saved appearance.

use super::{Buttons, PrefsCmd};
use crate::config::settings::AppearanceSettings;
use crate::geom::{px, Color, Rect};
use crate::i18n::{self, text_in, Lang};
use crate::sys::d2d::{Align, Gfx, PixelImage};
use crate::sys::fonts;
use crate::ui::appearance::{self, ColorKey, ColorSet};
use crate::ui::draw::{font, Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, ComboLook, BUTTON_H};
use crate::ui::widgets::listview::{draw_scrollbar, thumb_rect, ScrollState};

const ROW: i32 = 20;
const GAP: i32 = 6;
const GROUP_GAP: i32 = 14;
const CONTROL_H: i32 = 22;
const CELL_H: i32 = 24;
const SWATCH_W: i32 = 30;
const SWATCH_H: i32 = 18;
const RESET_W: i32 = 16;
const FONT_PITCH: i32 = 28;
const FAMILY_W: i32 = 200;
const SIZE_W: i32 = 110;
const SCHEME_W: i32 = 160;
const SEGMENT_PAD: i32 = 14;
const LIST_ROWS: usize = 10;
const LIST_ROW: i32 = 20;
const LIST_MIN_W: i32 = 220;
const SCROLL_W: i32 = 10;
const PICK_PAD: i32 = 10;
const SQUARE_W: i32 = 180;
const SQUARE_H: i32 = 120;
const BAR_H: i32 = 12;
const PREVIEW_W: i32 = 48;
const HEX_W: i32 = 96;
/// The interface sizes offered (percent).
const SCALES: [u32; 9] = [90, 95, 100, 105, 110, 115, 120, 125, 130];
/// Image ids of the picker's square and bar (device bitmaps are cached by id).
const SQUARE_ID: u64 = 0x4C4F_5245_4D48_5300;
const BAR_ID: u64 = 0x4C4F_5245_4D4C_4200;

const RESET_ALL: usize = 0;
const IMPORT: usize = 1;
const EXPORT: usize = 2;

const VK_BACK: u32 = 0x08;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_DELETE: u32 = 0x2E;
const VK_F4: u32 = 0x73;

/// A combo of the page.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Combo {
    Scheme,
    UiFamily,
    UiSize,
    ListFamily,
    ListSize,
    LyricsFamily,
    MonoFamily,
}

impl Combo {
    /// The font combos, in page order.
    const FONTS: [Combo; 6] = [
        Combo::UiFamily,
        Combo::UiSize,
        Combo::ListFamily,
        Combo::ListSize,
        Combo::LyricsFamily,
        Combo::MonoFamily,
    ];

    fn is_family(self) -> bool {
        matches!(
            self,
            Combo::UiFamily | Combo::ListFamily | Combo::LyricsFamily | Combo::MonoFamily
        )
    }
}

/// A control of the page that takes the keyboard focus.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ColorsItem {
    /// The Light | Dark switch.
    Theme,
    Combo(Combo),
    /// The swatch of `ColorKey::ALL[i]`.
    Swatch(usize),
    /// Reset all · Import… · Export….
    Button(usize),
}

/// What an event did.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    None,
    Redraw,
    /// `[appearance]` changed (preview it, Apply turns on).
    Changed,
    /// Import… / Export…: the application shows a file dialog.
    Command(PrefsCmd),
}

/// An open list below (or above) a combo.
struct DropList {
    combo: Combo,
    items: Vec<String>,
    /// Indices into `items` that match `filter`.
    shown: Vec<usize>,
    filter: String,
    searchable: bool,
    /// Index into `shown`.
    hot: Option<usize>,
    top: usize,
    rect: Rect,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum PickDrag {
    Square,
    Bar,
}

/// The colour picker of one swatch.
struct Picker {
    key: ColorKey,
    /// The override when it opened (Esc restores it).
    before: Option<String>,
    /// The colour when it opened (left half of the preview).
    old: Color,
    h: f32,
    s: f32,
    l: f32,
    /// Hex digits typed so far (`#` left out).
    hex: String,
    /// The next digit typed starts a new value.
    fresh: bool,
    drag: Option<PickDrag>,
    rect: Rect,
    square: Rect,
    bar: Rect,
    preview: Rect,
    hex_r: Rect,
    buttons: Buttons,
    image: Option<PixelImage>,
}

enum Overlay {
    None,
    List(DropList),
    Picker(Box<Picker>),
}

#[derive(Default)]
struct Lay {
    colors_title: Rect,
    theme_label: Rect,
    segments: [Rect; 2],
    scheme_label: Rect,
    scheme: Rect,
    swatches: [Rect; 12],
    labels: [Rect; 12],
    resets: [Rect; 12],
    cells: [Rect; 12],
    warning: Rect,
    fonts_title: Rect,
    font_labels: [Rect; 4],
    /// In [`Combo::FONTS`] order.
    combos: [Rect; 6],
    /// The whole client area (overlays stay inside it).
    client: Rect,
}

pub struct ColorsPage {
    /// The theme edited.
    dark: bool,
    l: Lay,
    buttons: Buttons,
    hover: Option<ColorsItem>,
    /// The × of a swatch under the mouse.
    hover_reset: Option<usize>,
    overlay: Overlay,
    /// The installed families, read the first time a family list opens.
    families: Option<Vec<String>>,
    scale: f32,
}

fn tr(key: &'static str) -> &'static str {
    text_in(i18n::lang(), key)
}

fn button_labels_in(lang: Lang) -> [&'static str; 3] {
    [
        text_in(lang, "appearance.reset_all"),
        text_in(lang, "appearance.import"),
        text_in(lang, "appearance.export"),
    ]
}

impl Default for ColorsPage {
    fn default() -> ColorsPage {
        ColorsPage::new(false)
    }
}

impl ColorsPage {
    /// The page editing the theme in effect (`dark`).
    pub fn new(dark: bool) -> ColorsPage {
        ColorsPage {
            dark,
            l: Lay::default(),
            buttons: Buttons::new(&button_labels_in(i18n::lang()), None),
            hover: None,
            hover_reset: None,
            overlay: Overlay::None,
            families: None,
            scale: 1.0,
        }
    }

    /// The theme edited.
    pub fn editing_dark(&self) -> bool {
        self.dark
    }

    pub fn set_editing_dark(&mut self, dark: bool) {
        self.dark = dark;
    }

    /// The installed families (the snapshot gives its own).
    pub fn set_families(&mut self, families: Vec<String>) {
        self.families = Some(families);
    }

    pub fn relabel(&mut self) {
        self.buttons.labels = button_labels_in(i18n::lang()).to_vec();
    }

    /// Lays the page out in `area` of a `client` window area.
    pub fn layout(&mut self, gfx: &Gfx, area: Rect, client: Rect, s: f32) {
        self.layout_in(gfx, i18n::lang(), area, client, s);
    }

    fn layout_in(&mut self, gfx: &Gfx, lang: Lang, area: Rect, client: Rect, s: f32) {
        self.scale = s;
        // An open list or picker stays (the live preview lays every window
        // out again while a colour is dragged); resizing closes it.
        let measure = |key: &'static str, w: u16| -> i32 {
            gfx.measure(text_in(lang, key), font(s, w)).ceil() as i32
        };
        let (x, w) = (area.x, area.w);
        let gap = px(GAP, s);
        let ch = px(CONTROL_H, s);
        let mut l = Lay {
            client,
            ..Lay::default()
        };
        let mut y = area.y;
        l.colors_title = Rect::new(x, y, w, px(ROW, s));
        y += px(ROW, s) + gap;
        // Theme: [Light | Dark]    Scheme: [combo]
        let tl = measure("appearance.theme", W_REGULAR);
        l.theme_label = Rect::new(x, y, tl, ch);
        let seg_w = [
            measure("appearance.theme_light", W_REGULAR),
            measure("appearance.theme_dark", W_REGULAR),
        ]
        .into_iter()
        .max()
        .unwrap_or(0)
            + 2 * px(SEGMENT_PAD, s);
        let sx = x + tl + gap;
        l.segments = [
            Rect::new(sx, y, seg_w, ch),
            Rect::new(sx + seg_w - 1, y, seg_w, ch),
        ];
        let after = l.segments[1].right() + px(GROUP_GAP, s);
        let sl = measure("appearance.scheme", W_REGULAR);
        l.scheme_label = Rect::new(after, y, sl, ch);
        let combo_x = after + sl + gap;
        let combo_w = px(SCHEME_W, s).min(area.right() - combo_x).max(px(60, s));
        l.scheme = Rect::new(combo_x, y, combo_w, ch);
        y += ch + px(8, s);
        // Two columns of six swatches.
        let col_w = (w - gap) / 2;
        let cell_h = px(CELL_H, s);
        for (i, _) in ColorKey::ALL.iter().enumerate() {
            let (c, r) = (i / 6, i % 6);
            let cx = x + c as i32 * (col_w + gap);
            let cy = y + r as i32 * cell_h;
            let cell = Rect::new(cx, cy, col_w, cell_h);
            let sw = Rect::new(
                cx,
                cy + (cell_h - px(SWATCH_H, s)) / 2,
                px(SWATCH_W, s),
                px(SWATCH_H, s),
            );
            let rw = px(RESET_W, s);
            let reset = Rect::new(cell.right() - rw, cy + (cell_h - rw) / 2, rw, rw);
            let lx = sw.right() + px(8, s);
            l.cells[i] = cell;
            l.swatches[i] = sw;
            l.labels[i] = Rect::new(lx, cy, (reset.x - px(4, s) - lx).max(0), cell_h);
            l.resets[i] = reset;
        }
        y += 6 * cell_h + px(2, s);
        l.warning = Rect::new(x, y, w, px(ROW, s));
        y += px(ROW, s) + gap;
        let bh = px(BUTTON_H, s);
        let mut bx = x;
        self.buttons.labels = button_labels_in(lang).to_vec();
        self.buttons.rects = self
            .buttons
            .labels
            .iter()
            .map(|label| {
                let bw = controls::button_width(gfx, label, s);
                let r = Rect::new(bx, y, bw, bh);
                bx += bw + gap;
                r
            })
            .collect();
        y += bh + px(GROUP_GAP, s);
        l.fonts_title = Rect::new(x, y, w, px(ROW, s));
        y += px(ROW, s) + gap;
        let keys = [
            "appearance.font_ui",
            "appearance.font_playlist",
            "appearance.font_lyrics",
            "appearance.font_mono",
        ];
        let label_w = keys
            .iter()
            .map(|k| measure(k, W_REGULAR))
            .max()
            .unwrap_or(0);
        let fx = x + label_w + px(12, s);
        let size_w = px(SIZE_W, s);
        let fam_w = px(FAMILY_W, s)
            .min(area.right() - fx - gap - size_w)
            .max(px(80, s));
        let pitch = px(FONT_PITCH, s);
        for (i, r) in l.font_labels.iter_mut().enumerate() {
            *r = Rect::new(x, y + i as i32 * pitch, label_w, ch);
        }
        l.combos = [
            Rect::new(fx, y, fam_w, ch),
            Rect::new(fx + fam_w + gap, y, size_w, ch),
            Rect::new(fx, y + pitch, fam_w, ch),
            Rect::new(fx + fam_w + gap, y + pitch, size_w, ch),
            Rect::new(fx, y + 2 * pitch, fam_w, ch),
            Rect::new(fx, y + 3 * pitch, fam_w, ch),
        ];
        self.l = l;
    }

    /// Every control's rectangle (for the fitting tests).
    #[cfg(test)]
    fn all_rects(&self) -> Vec<Rect> {
        let l = &self.l;
        let mut v = vec![l.theme_label, l.scheme_label, l.scheme];
        v.extend(l.segments);
        v.extend(l.cells);
        v.extend(l.font_labels);
        v.extend(l.combos);
        v.extend(self.buttons.rects.iter().copied());
        v
    }

    pub fn focus_order(&self) -> Vec<ColorsItem> {
        let mut v = vec![ColorsItem::Theme, ColorsItem::Combo(Combo::Scheme)];
        v.extend((0..ColorKey::ALL.len()).map(ColorsItem::Swatch));
        v.extend((0..3).map(ColorsItem::Button));
        v.extend(Combo::FONTS.into_iter().map(ColorsItem::Combo));
        v
    }

    pub fn overlay_open(&self) -> bool {
        !matches!(self.overlay, Overlay::None)
    }

    fn combo_rect(&self, c: Combo) -> Rect {
        match c {
            Combo::Scheme => self.l.scheme,
            _ => Combo::FONTS
                .iter()
                .position(|&f| f == c)
                .map_or_else(Rect::default, |i| self.l.combos[i]),
        }
    }

    fn item_at(&self, x: i32, y: i32) -> Option<ColorsItem> {
        let l = &self.l;
        if l.segments.iter().any(|r| r.contains(x, y)) {
            return Some(ColorsItem::Theme);
        }
        if l.scheme.contains(x, y) {
            return Some(ColorsItem::Combo(Combo::Scheme));
        }
        if let Some(i) = l
            .swatches
            .iter()
            .zip(l.labels.iter())
            .position(|(s, lb)| s.contains(x, y) || lb.contains(x, y))
        {
            return Some(ColorsItem::Swatch(i));
        }
        if let Some(i) = self.buttons.rects.iter().position(|r| r.contains(x, y)) {
            return Some(ColorsItem::Button(i));
        }
        Combo::FONTS
            .iter()
            .zip(l.combos.iter())
            .find(|(_, r)| r.contains(x, y))
            .map(|(&c, _)| ColorsItem::Combo(c))
    }

    /// The overrides of the theme edited.
    fn overrides(&self, a: &AppearanceSettings) -> ColorSet {
        ColorSet::from_table(a.colors(self.dark))
    }

    /// The theme edited with its overrides (what the swatches show).
    fn tokens(&self, a: &AppearanceSettings) -> Tokens {
        appearance::tokens_with(self.dark, &self.overrides(a))
    }

    /// Sets (or, back at the theme's own colour, removes) the override of `k`.
    fn put_color(&self, a: &mut AppearanceSettings, k: ColorKey, c: Option<Color>) {
        let base = if self.dark {
            Tokens::dark()
        } else {
            Tokens::light()
        };
        let own = appearance::value(&base, k);
        // Alternate rows are off by default: any colour turns them on.
        let keep = match c {
            Some(c) => k == ColorKey::AltRow || c != own,
            None => false,
        };
        let map = a.colors_mut(self.dark);
        match c.filter(|_| keep) {
            Some(c) => {
                map.insert(k.name().to_owned(), appearance::to_hex(c));
            }
            None => {
                map.remove(k.name());
            }
        }
    }

    /// The scheme combo's text: Default, a built-in scheme or Custom.
    fn scheme_name(&self, a: &AppearanceSettings) -> &'static str {
        let o = self.overrides(a);
        if o.is_empty() {
            return tr("appearance.preset.default");
        }
        appearance::presets(self.dark)
            .find(|p| p.colors() == o)
            .map_or_else(|| tr("appearance.preset.custom"), |p| tr(p.key))
    }

    fn combo_text(&self, c: Combo, a: &AppearanceSettings) -> String {
        let same = || tr("appearance.same_font").to_owned();
        let own = |s: &str, empty: String| {
            if s.trim().is_empty() {
                empty
            } else {
                s.trim().to_owned()
            }
        };
        match c {
            Combo::Scheme => self.scheme_name(a).to_owned(),
            Combo::UiFamily => own(&a.font_family, tr("appearance.font_default").to_owned()),
            Combo::UiSize => percent(a.font_scale),
            Combo::ListFamily => own(&a.playlist_font_family, same()),
            Combo::ListSize => points(a.playlist_font_size),
            Combo::LyricsFamily => own(&a.lyrics_font_family, same()),
            Combo::MonoFamily => own(&a.mono_font_family, same()),
        }
    }

    // ----- lists -------------------------------------------------------------

    fn ensure_families(&mut self, gfx: &Gfx) {
        if self.families.is_none() {
            self.families = Some(fonts::system_families(gfx));
        }
    }

    fn list_items(&self, c: Combo) -> Vec<String> {
        match c {
            Combo::Scheme => {
                let mut v = vec![tr("appearance.preset.default").to_owned()];
                v.extend(appearance::presets(self.dark).map(|p| tr(p.key).to_owned()));
                v
            }
            Combo::UiSize => SCALES.iter().map(|&p| percent(p)).collect(),
            Combo::ListSize => std::iter::once(0)
                .chain(fonts::PLAYLIST_PT_RANGE.0..=fonts::PLAYLIST_PT_RANGE.1)
                .map(points)
                .collect(),
            _ => {
                let first = if c == Combo::UiFamily {
                    tr("appearance.font_default")
                } else {
                    tr("appearance.same_font")
                };
                std::iter::once(first.to_owned())
                    .chain(self.families.iter().flatten().cloned())
                    .collect()
            }
        }
    }

    /// The entry of `c` in effect (an index into its items).
    fn list_current(&self, c: Combo, items: &[String], a: &AppearanceSettings) -> Option<usize> {
        let fam = |s: &str| {
            if s.trim().is_empty() {
                Some(0)
            } else {
                items
                    .iter()
                    .skip(1)
                    .position(|f| f.eq_ignore_ascii_case(s.trim()))
                    .map(|i| i + 1)
            }
        };
        match c {
            Combo::Scheme => {
                let o = self.overrides(a);
                if o.is_empty() {
                    Some(0)
                } else {
                    appearance::presets(self.dark)
                        .position(|p| p.colors() == o)
                        .map(|i| i + 1)
                }
            }
            Combo::UiSize => SCALES.iter().position(|&p| p == a.font_scale),
            Combo::ListSize => {
                if a.playlist_font_size == 0 {
                    Some(0)
                } else {
                    Some((a.playlist_font_size - fonts::PLAYLIST_PT_RANGE.0 + 1) as usize)
                }
            }
            Combo::UiFamily => fam(&a.font_family),
            Combo::ListFamily => fam(&a.playlist_font_family),
            Combo::LyricsFamily => fam(&a.lyrics_font_family),
            Combo::MonoFamily => fam(&a.mono_font_family),
        }
    }

    fn open_list(&mut self, gfx: &Gfx, c: Combo, a: &AppearanceSettings) {
        if c.is_family() {
            self.ensure_families(gfx);
        }
        let s = self.scale;
        let items = self.list_items(c);
        let cur = self.list_current(c, &items, a);
        let anchor = self.combo_rect(c);
        let searchable = c.is_family();
        let rows = items.len().min(LIST_ROWS) as i32;
        let head = if searchable { px(LIST_ROW + 6, s) } else { 0 };
        let h = rows * px(LIST_ROW, s) + head + 2;
        let w = anchor.w.max(px(LIST_MIN_W, s).min(self.l.client.w));
        let client = self.l.client;
        let x = anchor.x.min(client.right() - w).max(client.x);
        let below = anchor.bottom() + 1;
        let y = if below + h <= client.bottom() {
            below
        } else {
            (anchor.y - 1 - h).max(client.y)
        };
        let shown: Vec<usize> = (0..items.len()).collect();
        let mut list = DropList {
            combo: c,
            items,
            shown,
            filter: String::new(),
            searchable,
            hot: cur,
            top: 0,
            rect: Rect::new(x, y, w, h),
        };
        list.scroll_to_hot();
        self.overlay = Overlay::List(list);
    }

    /// Entry `item` (an index into the items) of the list of `c` was picked.
    fn choose(&mut self, c: Combo, item: usize, items: &[String], a: &mut AppearanceSettings) {
        let family = || {
            if item == 0 {
                String::new()
            } else {
                items.get(item).cloned().unwrap_or_default()
            }
        };
        match c {
            Combo::Scheme => {
                let map = a.colors_mut(self.dark);
                map.clear();
                if item > 0 {
                    if let Some(p) = appearance::presets(self.dark).nth(item - 1) {
                        *map = p.colors().to_table();
                    }
                }
            }
            Combo::UiSize => a.font_scale = SCALES.get(item).copied().unwrap_or(100),
            Combo::ListSize => {
                a.playlist_font_size = if item == 0 {
                    0
                } else {
                    (fonts::PLAYLIST_PT_RANGE.0 + item as u32 - 1).min(fonts::PLAYLIST_PT_RANGE.1)
                }
            }
            Combo::UiFamily => a.font_family = family(),
            Combo::ListFamily => a.playlist_font_family = family(),
            Combo::LyricsFamily => a.lyrics_font_family = family(),
            Combo::MonoFamily => a.mono_font_family = family(),
        }
    }

    /// Picks the hot entry of the open list and closes it.
    fn choose_hot(&mut self, a: &mut AppearanceSettings) -> Change {
        let Overlay::List(list) = std::mem::replace(&mut self.overlay, Overlay::None) else {
            return Change::None;
        };
        let Some(item) = list.hot.and_then(|h| list.shown.get(h).copied()) else {
            return Change::Redraw;
        };
        let before = a.clone();
        self.choose(list.combo, item, &list.items, a);
        if *a == before {
            Change::Redraw
        } else {
            Change::Changed
        }
    }

    // ----- picker ------------------------------------------------------------

    fn open_picker(&mut self, gfx: &Gfx, i: usize, a: &AppearanceSettings) {
        let Some(&key) = ColorKey::ALL.get(i) else {
            return;
        };
        let s = self.scale;
        let t = self.tokens(a);
        let c = appearance::value(&t, key);
        let (h, sat, l) = appearance::to_hsl(c);
        let pad = px(PICK_PAD, s);
        let gap = px(GAP, s);
        let sq = (px(SQUARE_W, s), px(SQUARE_H, s));
        let bh = px(BUTTON_H, s);
        let ch = px(CONTROL_H, s);
        let w = pad + sq.0 + pad + px(PREVIEW_W, s) + pad;
        let hgt = pad + sq.1 + pad + px(BAR_H, s) + pad + ch + pad + bh + pad;
        let anchor = self.l.swatches[i];
        let client = self.l.client;
        let x = anchor.x.min(client.right() - w - 2).max(client.x + 2);
        let below = anchor.bottom() + 2;
        let y = if below + hgt <= client.bottom() - 2 {
            below
        } else {
            (anchor.y - 2 - hgt).max(client.y + 2)
        };
        let rect = Rect::new(x, y, w, hgt);
        let square = Rect::new(x + pad, y + pad, sq.0, sq.1);
        let bar = Rect::new(x + pad, square.bottom() + pad, sq.0, px(BAR_H, s));
        let preview = Rect::new(square.right() + pad, y + pad, px(PREVIEW_W, s), px(36, s));
        let hex_r = Rect::new(
            x + pad + gfx.measure(tr("appearance.hex"), font(s, W_REGULAR)).ceil() as i32 + gap,
            bar.bottom() + pad,
            px(HEX_W, s),
            ch,
        );
        let mut buttons = Buttons::new(&[tr("appearance.reset"), crate::t!("common.ok")], Some(1));
        buttons.layout(
            gfx,
            Rect::new(x + pad, hex_r.bottom() + pad, w - 2 * pad, bh),
            s,
        );
        let image = Some(square_image(square.w.max(1) as u32, square.h.max(1) as u32));
        let before = a.colors(self.dark).get(key.name()).cloned();
        self.overlay = Overlay::Picker(Box::new(Picker {
            key,
            before,
            old: c,
            h,
            s: sat,
            l,
            hex: appearance::to_hex(c)[1..].to_owned(),
            fresh: true,
            drag: None,
            rect,
            square,
            bar,
            preview,
            hex_r,
            buttons,
            image,
        }));
    }

    /// The picker's colour changed: into the overrides.
    fn picker_apply(&mut self, a: &mut AppearanceSettings) -> Change {
        let Overlay::Picker(p) = &mut self.overlay else {
            return Change::None;
        };
        let c = appearance::from_hsl(p.h, p.s, p.l);
        p.hex = appearance::to_hex(c)[1..].to_owned();
        p.fresh = true;
        let key = p.key;
        let before = a.clone();
        self.put_color(a, key, Some(c));
        if *a == before {
            Change::Redraw
        } else {
            Change::Changed
        }
    }

    fn picker_drag(&mut self, x: i32, y: i32, a: &mut AppearanceSettings) -> Change {
        let Overlay::Picker(p) = &mut self.overlay else {
            return Change::None;
        };
        match p.drag {
            Some(PickDrag::Square) => {
                let r = p.square;
                p.h = frac(x - r.x, r.w) * 360.0;
                p.s = 1.0 - frac(y - r.y, r.h);
                if p.l <= 0.02 || p.l >= 0.98 {
                    // A black or white colour gets a visible hue.
                    p.l = 0.5;
                }
            }
            Some(PickDrag::Bar) => {
                let r = p.bar;
                p.l = frac(x - r.x, r.w);
            }
            None => return Change::None,
        }
        self.picker_apply(a)
    }

    /// Esc: the override as it was when the picker opened.
    fn picker_cancel(&mut self, a: &mut AppearanceSettings) -> Change {
        let Overlay::Picker(p) = std::mem::replace(&mut self.overlay, Overlay::None) else {
            return Change::None;
        };
        let map = a.colors_mut(self.dark);
        let now = map.get(p.key.name()).cloned();
        if now == p.before {
            return Change::Redraw;
        }
        match p.before {
            Some(v) => {
                map.insert(p.key.name().to_owned(), v);
            }
            None => {
                map.remove(p.key.name());
            }
        }
        Change::Changed
    }

    fn picker_reset(&mut self, a: &mut AppearanceSettings) -> Change {
        let Overlay::Picker(p) = std::mem::replace(&mut self.overlay, Overlay::None) else {
            return Change::None;
        };
        let before = a.clone();
        self.put_color(a, p.key, None);
        if *a == before {
            Change::Redraw
        } else {
            Change::Changed
        }
    }

    fn picker_hex_char(&mut self, ch: char, a: &mut AppearanceSettings) -> Change {
        let Overlay::Picker(p) = &mut self.overlay else {
            return Change::None;
        };
        if !ch.is_ascii_hexdigit() {
            return Change::None;
        }
        if p.fresh {
            p.hex.clear();
            p.fresh = false;
        }
        if p.hex.len() >= 6 {
            return Change::None;
        }
        p.hex.push(ch.to_ascii_uppercase());
        if p.hex.len() < 6 {
            return Change::Redraw;
        }
        let Some(c) = appearance::parse_hex(&p.hex) else {
            return Change::Redraw;
        };
        let (h, s, l) = appearance::to_hsl(c);
        (p.h, p.s, p.l) = (h, s, l);
        let key = p.key;
        let before = a.clone();
        self.put_color(a, key, Some(c));
        if let Overlay::Picker(p) = &mut self.overlay {
            p.fresh = true;
        }
        if *a == before {
            Change::Redraw
        } else {
            Change::Changed
        }
    }

    /// Closes the list or the picker (a click outside, another page).
    pub fn close_overlay(&mut self) -> bool {
        let open = self.overlay_open();
        self.overlay = Overlay::None;
        open
    }

    // ----- events ------------------------------------------------------------

    /// Mouse moved; whether to redraw.
    pub fn hover_at(&mut self, x: i32, y: i32) -> bool {
        match &mut self.overlay {
            Overlay::List(list) => {
                let hot = list.row_at(x, y, self.scale).or(list.hot);
                return std::mem::replace(&mut list.hot, hot) != hot;
            }
            Overlay::Picker(p) => return p.buttons.hover_at(x, y),
            Overlay::None => {}
        }
        let h = self.item_at(x, y);
        let r = self.l.resets.iter().position(|r| r.contains(x, y));
        let b = self.buttons.hover_at(x, y);
        let changed = h != self.hover || r != self.hover_reset;
        self.hover = h;
        self.hover_reset = r;
        changed || b
    }

    /// A drag of the picker's square or bar.
    pub fn dragging(&self) -> bool {
        matches!(&self.overlay, Overlay::Picker(p) if p.drag.is_some())
    }

    pub fn drag_to(&mut self, x: i32, y: i32, a: &mut AppearanceSettings) -> Change {
        self.picker_drag(x, y, a)
    }

    pub fn leave(&mut self) {
        self.hover = None;
        self.hover_reset = None;
        self.buttons.hover = None;
        if let Overlay::Picker(p) = &mut self.overlay {
            p.buttons.hover = None;
        }
    }

    /// Left button down: the control pressed (for the focus), whether to
    /// capture the mouse and what changed; `None` outside the page.
    pub fn mouse_down(
        &mut self,
        gfx: &Gfx,
        x: i32,
        y: i32,
        a: &mut AppearanceSettings,
    ) -> Option<(Option<ColorsItem>, bool, Change)> {
        match &mut self.overlay {
            Overlay::List(list) => {
                if !list.rect.contains(x, y) {
                    self.overlay = Overlay::None;
                    return Some((None, false, Change::Redraw));
                }
                if let Some(r) = list.row_at(x, y, self.scale) {
                    list.hot = Some(r);
                    let c = self.choose_hot(a);
                    return Some((None, false, c));
                }
                return Some((None, false, Change::None));
            }
            Overlay::Picker(p) => {
                if !p.rect.contains(x, y) {
                    self.overlay = Overlay::None;
                    return Some((None, false, Change::Redraw));
                }
                if p.square.contains(x, y) {
                    p.drag = Some(PickDrag::Square);
                } else if p
                    .bar
                    .inset(-px(4, self.scale), 0, -px(4, self.scale), 0)
                    .contains(x, y)
                {
                    p.drag = Some(PickDrag::Bar);
                } else if let Some(i) = p.buttons.at(x, y) {
                    p.buttons.pressed = Some(i);
                    p.buttons.hover = Some(i);
                    return Some((None, true, Change::Redraw));
                } else {
                    if p.hex_r.contains(x, y) {
                        p.fresh = true;
                    }
                    return Some((None, false, Change::Redraw));
                }
                let c = self.picker_drag(x, y, a);
                return Some((None, true, c));
            }
            Overlay::None => {}
        }
        if let Some(i) = self.l.resets.iter().position(|r| r.contains(x, y)) {
            let k = ColorKey::ALL[i];
            if a.colors(self.dark).contains_key(k.name()) {
                self.put_color(a, k, None);
                return Some((Some(ColorsItem::Swatch(i)), false, Change::Changed));
            }
        }
        let item = self.item_at(x, y)?;
        let change = match item {
            ColorsItem::Theme => {
                self.dark = !self.l.segments[0].contains(x, y);
                Change::Redraw
            }
            ColorsItem::Combo(c) => {
                self.open_list(gfx, c, a);
                Change::Redraw
            }
            ColorsItem::Swatch(i) => {
                self.open_picker(gfx, i, a);
                Change::Redraw
            }
            ColorsItem::Button(i) => {
                self.buttons.pressed = Some(i);
                self.buttons.hover = Some(i);
                return Some((Some(item), true, Change::Redraw));
            }
        };
        Some((Some(item), false, change))
    }

    /// Left button up.
    pub fn mouse_up(&mut self, x: i32, y: i32, a: &mut AppearanceSettings) -> Change {
        if let Overlay::Picker(p) = &mut self.overlay {
            if p.drag.take().is_some() {
                return Change::Redraw;
            }
            return match p.buttons.release(x, y) {
                Some(0) => self.picker_reset(a),
                Some(_) => {
                    self.overlay = Overlay::None;
                    Change::Redraw
                }
                None => Change::Redraw,
            };
        }
        match self.buttons.release(x, y) {
            Some(i) => self.press(ColorsItem::Button(i), a),
            None => Change::Redraw,
        }
    }

    pub fn cancel_press(&mut self) {
        self.buttons.pressed = None;
        if let Overlay::Picker(p) = &mut self.overlay {
            p.drag = None;
            p.buttons.pressed = None;
        }
    }

    pub fn wheel(&mut self, delta: i32) -> bool {
        let Overlay::List(list) = &mut self.overlay else {
            return false;
        };
        let step = if delta > 0 { -3 } else { 3 };
        list.scroll_by(step);
        true
    }

    /// Space / Enter on `item` (the keyboard, a button released).
    fn press(&mut self, item: ColorsItem, a: &mut AppearanceSettings) -> Change {
        match item {
            ColorsItem::Theme => {
                self.dark = !self.dark;
                Change::Redraw
            }
            ColorsItem::Button(RESET_ALL) => {
                let map = a.colors_mut(self.dark);
                if map.is_empty() {
                    Change::Redraw
                } else {
                    map.clear();
                    Change::Changed
                }
            }
            ColorsItem::Button(IMPORT) => Change::Command(PrefsCmd::ImportScheme),
            ColorsItem::Button(EXPORT) => Change::Command(PrefsCmd::ExportScheme),
            _ => Change::None,
        }
    }

    /// A key while `item` has the focus (or an overlay is open): `None` when
    /// the page did not use it.
    pub fn key(
        &mut self,
        gfx: &Gfx,
        item: Option<ColorsItem>,
        vk: u32,
        alt: bool,
        a: &mut AppearanceSettings,
    ) -> Option<Change> {
        match &mut self.overlay {
            Overlay::List(list) => {
                let page = LIST_ROWS as isize;
                let c = match vk {
                    VK_ESCAPE | VK_TAB => {
                        self.overlay = Overlay::None;
                        Change::Redraw
                    }
                    VK_RETURN | VK_SPACE if vk == VK_RETURN || !list.searchable => {
                        self.choose_hot(a)
                    }
                    VK_UP => list.move_hot(-1),
                    VK_DOWN => list.move_hot(1),
                    VK_PRIOR => list.move_hot(-page),
                    VK_NEXT => list.move_hot(page),
                    VK_HOME => list.move_hot(isize::MIN / 2),
                    VK_END => list.move_hot(isize::MAX / 2),
                    VK_BACK if list.searchable => {
                        list.filter.pop();
                        list.refilter();
                        Change::Redraw
                    }
                    _ => return Some(Change::None),
                };
                return Some(c);
            }
            Overlay::Picker(p) => {
                let c = match vk {
                    VK_ESCAPE => self.picker_cancel(a),
                    VK_RETURN | VK_TAB => {
                        self.overlay = Overlay::None;
                        Change::Redraw
                    }
                    VK_BACK => {
                        if p.fresh {
                            p.hex.clear();
                            p.fresh = false;
                        } else {
                            p.hex.pop();
                        }
                        Change::Redraw
                    }
                    VK_LEFT | VK_RIGHT => {
                        let d = if vk == VK_LEFT { -2.0 } else { 2.0 };
                        p.h = (p.h + d).rem_euclid(360.0);
                        self.picker_apply(a)
                    }
                    VK_UP | VK_DOWN => {
                        let d = if vk == VK_UP { 0.01 } else { -0.01 };
                        p.l = (p.l + d).clamp(0.0, 1.0);
                        self.picker_apply(a)
                    }
                    _ => Change::None,
                };
                return Some(c);
            }
            Overlay::None => {}
        }
        let item = item?;
        match (item, vk) {
            (ColorsItem::Theme, VK_LEFT | VK_RIGHT | VK_SPACE) => {
                self.dark = vk == VK_RIGHT || (vk == VK_SPACE && !self.dark);
                Some(Change::Redraw)
            }
            (ColorsItem::Combo(c), VK_SPACE | VK_RETURN | VK_F4) => {
                self.open_list(gfx, c, a);
                Some(Change::Redraw)
            }
            (ColorsItem::Combo(c), VK_DOWN) if alt => {
                self.open_list(gfx, c, a);
                Some(Change::Redraw)
            }
            (ColorsItem::Swatch(i), VK_SPACE | VK_RETURN) => {
                self.open_picker(gfx, i, a);
                Some(Change::Redraw)
            }
            (ColorsItem::Swatch(i), VK_DELETE | VK_BACK) => {
                let k = ColorKey::ALL[i];
                if a.colors(self.dark).contains_key(k.name()) {
                    self.put_color(a, k, None);
                    Some(Change::Changed)
                } else {
                    Some(Change::None)
                }
            }
            (ColorsItem::Button(_), VK_SPACE | VK_RETURN) => Some(self.press(item, a)),
            _ => None,
        }
    }

    /// A character typed: the font list's search, the picker's hex field.
    pub fn char(&mut self, ch: char, a: &mut AppearanceSettings) -> Change {
        match &mut self.overlay {
            Overlay::List(list) if list.searchable && !ch.is_control() => {
                list.filter.push(ch);
                list.refilter();
                Change::Redraw
            }
            Overlay::Picker(_) => self.picker_hex_char(ch, a),
            _ => Change::None,
        }
    }

    /// An imported scheme into the overrides (the themes the file has).
    pub fn import(&mut self, s: &appearance::Scheme, a: &mut AppearanceSettings) -> bool {
        let before = a.clone();
        if let Some(l) = &s.light {
            a.light = l.to_table();
        }
        if let Some(d) = &s.dark {
            a.dark = d.to_table();
        }
        *a != before
    }

    // ----- painting ----------------------------------------------------------

    pub fn paint(
        &self,
        cx: &Ctx,
        a: &AppearanceSettings,
        focus: Option<ColorsItem>,
        cues: bool,
        active: bool,
    ) {
        let (t, l) = (cx.t, &self.l);
        let title = cx.style_w(t.text, W_SEMIBOLD);
        cx.c.text(tr("appearance.colors"), l.colors_title, &title);
        cx.text(tr("appearance.theme"), l.theme_label, t.text);
        let rad = cx.radius();
        for (i, r) in l.segments.iter().enumerate() {
            let on = (i == 1) == self.dark;
            let hover = self.hover == Some(ColorsItem::Theme) && !on;
            let (bg, border) = if on {
                (t.selection, t.accent)
            } else if hover {
                (t.control_hover_bg, t.control_hover_border)
            } else {
                (t.control_bg, t.control_border)
            };
            cx.round_box(*r, rad, bg, border);
            let label = if i == 0 {
                tr("appearance.theme_light")
            } else {
                tr("appearance.theme_dark")
            };
            let color = if on { t.selection_text } else { t.text };
            cx.c.text(label, *r, &cx.style(color).align(Align::Center));
        }
        if cues && focus == Some(ColorsItem::Theme) {
            let r = l.segments[usize::from(self.dark)];
            controls::draw_focus_ring(cx, r.inset_all(cx.px(2)), rad - cx.px(2) as f32);
        }
        cx.text(tr("appearance.scheme"), l.scheme_label, t.text);
        let open_combo = match &self.overlay {
            Overlay::List(list) => Some(list.combo),
            _ => None,
        };
        self.paint_combo(cx, Combo::Scheme, a, focus, cues, open_combo);
        // Swatches.
        let tokens = self.tokens(a);
        let overrides = a.colors(self.dark);
        let picking = match &self.overlay {
            Overlay::Picker(p) => Some(p.key),
            _ => None,
        };
        for (i, k) in ColorKey::ALL.iter().enumerate() {
            let sw = l.swatches[i];
            let c = appearance::value(&tokens, *k);
            let hover = self.hover == Some(ColorsItem::Swatch(i)) || picking == Some(*k);
            let border = if hover { t.accent } else { t.control_border };
            cx.round_box(sw, rad, c, border);
            if c == border {
                cx.round_frame(sw, rad, t.control_border);
            }
            let label = text_in(i18n::lang(), k.label_key());
            cx.text(label, l.labels[i], t.text);
            let set = overrides.contains_key(k.name());
            if set {
                let rr = l.resets[i];
                if self.hover_reset == Some(i) {
                    cx.fill_round(rr, rad, t.hover_chrome);
                }
                cx.c.text(
                    "\u{00D7}",
                    rr,
                    &cx.style(t.text_secondary).align(Align::Center),
                );
            }
            if cues && focus == Some(ColorsItem::Swatch(i)) {
                let tw = cx.measure(label, W_REGULAR);
                let fr = Rect::new(
                    sw.x - cx.px(3),
                    l.cells[i].y + cx.px(2),
                    (l.labels[i].x - sw.x + tw.min(l.labels[i].w)) + cx.px(6),
                    l.cells[i].h - cx.px(4),
                );
                controls::draw_focus_ring(cx, fr, rad);
            }
        }
        if let Some((pair, ratio)) = appearance::low_contrast(&tokens) {
            let text = i18n::format(
                tr("appearance.contrast"),
                &[("pair", &tr(pair)), ("ratio", &format!("{ratio:.1}"))],
            );
            let warn = l.warning;
            let d = cx.px(14);
            let dot = Rect::new(warn.x, warn.y + (warn.h - d) / 2, d, d);
            cx.fill_round(dot, d as f32 / 2.0, t.accent);
            cx.c.text(
                "!",
                dot,
                &cx.style_w(t.checkbox_tick, W_SEMIBOLD).align(Align::Center),
            );
            cx.text(&text, warn.inset(0, 0, 0, d + cx.px(6)), t.text);
        }
        let bf = match focus {
            Some(ColorsItem::Button(i)) if cues => Some(i),
            _ => None,
        };
        let mut buttons = Buttons {
            labels: self.buttons.labels.clone(),
            rects: self.buttons.rects.clone(),
            hover: self.buttons.hover,
            pressed: self.buttons.pressed,
            default: None,
            disabled: vec![overrides.is_empty(), false, false],
        };
        if active && self.overlay_open() {
            buttons.hover = None;
        }
        buttons.draw(cx, bf);
        cx.c.text(tr("appearance.fonts"), l.fonts_title, &title);
        let keys = [
            "appearance.font_ui",
            "appearance.font_playlist",
            "appearance.font_lyrics",
            "appearance.font_mono",
        ];
        for (i, k) in keys.iter().enumerate() {
            cx.text(tr(k), l.font_labels[i], t.text);
        }
        for c in Combo::FONTS {
            self.paint_combo(cx, c, a, focus, cues, open_combo);
        }
    }

    fn paint_combo(
        &self,
        cx: &Ctx,
        c: Combo,
        a: &AppearanceSettings,
        focus: Option<ColorsItem>,
        cues: bool,
        open: Option<Combo>,
    ) {
        let r = self.combo_rect(c);
        let look = ComboLook {
            hover: self.hover == Some(ColorsItem::Combo(c)),
            open: open == Some(c),
            focused: cues && focus == Some(ColorsItem::Combo(c)),
            disabled: false,
        };
        controls::draw_combo(cx, r, &self.combo_text(c, a), look);
    }

    /// The open list or picker, over everything else of the window.
    pub fn paint_overlay(&self, cx: &Ctx, a: &AppearanceSettings) {
        match &self.overlay {
            Overlay::List(list) => list.paint(cx),
            Overlay::Picker(p) => p.paint(cx, a.colors(self.dark).contains_key(p.key.name())),
            Overlay::None => {}
        }
    }

    // ----- snapshot ----------------------------------------------------------

    /// Snapshot variants (`preferences:colors-and-fonts:<variant>`): `picker`
    /// (the accent's picker open), `fonts` (the interface family list open,
    /// filtered by "se"), `scheme` (the scheme list open).
    pub fn demo_open(&mut self, gfx: &Gfx, variant: &str, a: &mut AppearanceSettings) {
        for word in variant.split('-') {
            match word {
                "picker" => self.open_picker(gfx, 0, a),
                "fonts" => {
                    self.open_list(gfx, Combo::UiFamily, a);
                    for ch in "se".chars() {
                        self.char(ch, a);
                    }
                }
                "scheme" => self.open_list(gfx, Combo::Scheme, a),
                _ => {}
            }
        }
    }
}

fn percent(p: u32) -> String {
    i18n::format(tr("appearance.percent"), &[("n", &p)])
}

fn points(pt: u32) -> String {
    if pt == 0 {
        tr("appearance.same_size").to_owned()
    } else {
        i18n::format(tr("appearance.points"), &[("n", &pt)])
    }
}

fn frac(v: i32, len: i32) -> f32 {
    if len <= 1 {
        0.0
    } else {
        (v as f32 / (len - 1) as f32).clamp(0.0, 1.0)
    }
}

/// The hue (x) × saturation (y, full at the top) square at half lightness.
fn square_image(w: u32, h: u32) -> PixelImage {
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let s = 1.0 - frac(y as i32, h as i32);
        for x in 0..w {
            let hue = frac(x as i32, w as i32) * 360.0;
            let c = appearance::from_hsl(hue, s, 0.5);
            data.extend_from_slice(&[c.b, c.g, c.r, 255]);
        }
    }
    PixelImage {
        w,
        h,
        data,
        id: SQUARE_ID ^ (u64::from(w) << 16) ^ u64::from(h),
    }
}

/// Black → the colour → white for hue `h` and saturation `s`.
fn bar_image(w: u32, h: u32, hue: f32, s: f32) -> PixelImage {
    let row: Vec<[u8; 4]> = (0..w)
        .map(|x| {
            let c = appearance::from_hsl(hue, s, frac(x as i32, w as i32));
            [c.b, c.g, c.r, 255]
        })
        .collect();
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..h {
        for p in &row {
            data.extend_from_slice(p);
        }
    }
    PixelImage {
        w,
        h,
        data,
        id: BAR_ID ^ (u64::from(w) << 16) ^ u64::from(h),
    }
}

impl DropList {
    fn head_h(&self, s: f32) -> i32 {
        if self.searchable {
            px(LIST_ROW + 6, s)
        } else {
            0
        }
    }

    fn rows_rect(&self, s: f32) -> Rect {
        self.rect.inset(1 + self.head_h(s), 1, 1, 1)
    }

    fn visible(&self, s: f32) -> usize {
        (self.rows_rect(s).h / px(LIST_ROW, s).max(1)).max(1) as usize
    }

    fn row_at(&self, x: i32, y: i32, s: f32) -> Option<usize> {
        let r = self.rows_rect(s);
        if !r.contains(x, y) || x >= r.right() - self.scroll_w(s) {
            return None;
        }
        let i = self.top + ((y - r.y) / px(LIST_ROW, s).max(1)) as usize;
        (i < self.shown.len()).then_some(i)
    }

    fn scroll_w(&self, s: f32) -> i32 {
        if self.shown.len() > LIST_ROWS {
            px(SCROLL_W, s)
        } else {
            0
        }
    }

    fn scroll_to_hot(&mut self) {
        let n = LIST_ROWS;
        if let Some(h) = self.hot {
            if h < self.top {
                self.top = h;
            } else if h >= self.top + n {
                self.top = h + 1 - n;
            }
        }
        self.top = self.top.min(self.shown.len().saturating_sub(n));
    }

    fn scroll_by(&mut self, d: isize) {
        let max = self.shown.len().saturating_sub(LIST_ROWS);
        self.top = (self.top as isize + d).clamp(0, max as isize) as usize;
    }

    fn move_hot(&mut self, d: isize) -> Change {
        if self.shown.is_empty() {
            return Change::None;
        }
        let last = self.shown.len() as isize - 1;
        let cur = self
            .hot
            .map_or(if d > 0 { -1 } else { last + 1 }, |h| h as isize);
        self.hot = Some((cur.saturating_add(d)).clamp(0, last) as usize);
        self.scroll_to_hot();
        Change::Redraw
    }

    fn refilter(&mut self) {
        let f = self.filter.to_lowercase();
        self.shown = (0..self.items.len())
            .filter(|&i| f.is_empty() || (i > 0 && self.items[i].to_lowercase().contains(&f)))
            .collect();
        // The first family whose name starts with the text, else the first one.
        self.hot = self
            .shown
            .iter()
            .position(|&i| !f.is_empty() && self.items[i].to_lowercase().starts_with(&f))
            .or((!self.shown.is_empty()).then_some(0));
        self.top = 0;
        self.scroll_to_hot();
    }

    fn paint(&self, cx: &Ctx) {
        let t = cx.t;
        let s = cx.s;
        cx.c.fill(self.rect, t.menu_bg);
        cx.c.frame(self.rect, t.menu_border, 1);
        if self.searchable {
            let head = Rect::new(
                self.rect.x + cx.px(4),
                self.rect.y + cx.px(4),
                self.rect.w - cx.px(8),
                self.head_h(s) - cx.px(6),
            );
            let inner = controls::draw_search_frame(cx, head, true);
            let text_r = inner.inset(0, cx.px(4), 0, cx.px(4));
            if self.filter.is_empty() {
                cx.text(tr("appearance.search"), text_r, t.text_disabled);
            } else {
                let shown = format!("{}|", self.filter);
                cx.text(&shown, text_r, t.text);
            }
        }
        let rows = self.rows_rect(s);
        let row_h = px(LIST_ROW, s);
        let sw = self.scroll_w(s);
        cx.c.push_clip(rows);
        if self.shown.is_empty() {
            cx.text(
                tr("appearance.no_fonts"),
                Rect::new(rows.x + cx.px(8), rows.y, rows.w - cx.px(16), row_h),
                t.text_secondary,
            );
        }
        for (n, &i) in self
            .shown
            .iter()
            .enumerate()
            .skip(self.top)
            .take(self.visible(s))
        {
            let y = rows.y + (n - self.top) as i32 * row_h;
            let r = Rect::new(rows.x, y, rows.w - sw, row_h);
            let hot = self.hot == Some(n);
            if hot {
                cx.c.fill(r, t.menu_hover);
            }
            let color = if hot { t.menu_hover_text } else { t.text };
            let label = self.items.get(i).map_or("", String::as_str);
            cx.text(label, r.inset(0, cx.px(8), 0, cx.px(8)), color);
        }
        cx.c.pop_clip();
        if sw > 0 {
            let sb = Rect::new(rows.right() - sw, rows.y, sw, rows.h);
            let content = self.shown.len() as u64 * row_h as u64;
            let thumb = thumb_rect(sb, content, rows.h, self.top as i64 * row_h as i64, true, s);
            draw_scrollbar(cx, sb, thumb, ScrollState::Normal);
        }
    }
}

impl Picker {
    fn paint(&self, cx: &Ctx, overridden: bool) {
        let t = cx.t;
        let s = cx.s;
        cx.c.fill(self.rect, t.menu_bg);
        cx.c.frame(self.rect, t.menu_border, 1);
        if let Some(img) = &self.image {
            cx.c.image(img, self.square);
        }
        cx.c.frame(self.square, t.line, 1);
        // The marker: a white ring inside a dark one.
        let mx = self.square.x as f32 + self.h / 360.0 * (self.square.w - 1) as f32;
        let my = self.square.y as f32 + (1.0 - self.s) * (self.square.h - 1) as f32;
        let d = px(10, s) as f32;
        cx.c.push_clip(self.square);
        cx.ring(mx, my, d + 2.0, Color::BLACK);
        cx.ring(mx, my, d, Color::WHITE);
        cx.c.pop_clip();
        let bar = bar_image(
            self.bar.w.max(1) as u32,
            self.bar.h.max(1) as u32,
            self.h,
            self.s,
        );
        cx.c.image_fresh(&bar, self.bar);
        cx.c.frame(self.bar, t.line, 1);
        let bx = self.bar.x + ((self.bar.w - 1) as f32 * self.l).round() as i32;
        let knob = Rect::new(
            bx - px(2, s),
            self.bar.y - px(3, s),
            px(5, s),
            self.bar.h + px(6, s),
        );
        cx.c.fill(knob, t.text);
        cx.c.fill(knob.inset_all(1), t.menu_bg);
        // Before | now.
        let now = appearance::from_hsl(self.h, self.s, self.l);
        let half = self.preview.w / 2;
        cx.c.fill(
            Rect::new(self.preview.x, self.preview.y, half, self.preview.h),
            self.old,
        );
        cx.c.fill(
            Rect::new(
                self.preview.x + half,
                self.preview.y,
                self.preview.w - half,
                self.preview.h,
            ),
            now,
        );
        cx.c.frame(self.preview, t.line, 1);
        let label_r = Rect::new(
            self.square.x,
            self.hex_r.y,
            self.hex_r.x - self.square.x,
            self.hex_r.h,
        );
        cx.text(tr("appearance.hex"), label_r, t.text);
        let inner = controls::draw_edit_frame(cx, self.hex_r, true);
        let text = if self.fresh {
            format!("#{}", self.hex)
        } else {
            format!("#{}|", self.hex)
        };
        cx.text(&text, inner.inset(0, cx.px(4), 0, cx.px(4)), t.text);
        let mut buttons = Buttons {
            labels: self.buttons.labels.clone(),
            rects: self.buttons.rects.clone(),
            hover: self.buttons.hover,
            pressed: self.buttons.pressed,
            default: Some(1),
            disabled: vec![!overridden, false],
        };
        // The Reset button sits at the left.
        if let Some(r) = buttons.rects.first_mut() {
            r.x = self.square.x;
        }
        buttons.draw(cx, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::appearance::PRESETS;

    fn page(gfx: &Gfx, lang: Lang, s: f32, small: bool) -> (ColorsPage, Rect, Rect) {
        let size = if small {
            (px(640, s), px(480, s))
        } else {
            (px(720, s), px(520, s))
        };
        let area = super::super::prefs::content_rect(size, s);
        let client = Rect::new(0, 0, size.0, size.1);
        let mut p = ColorsPage::new(false);
        p.layout_in(gfx, lang, area, client, s);
        (p, area, client)
    }

    /// Every control lies inside the page, in both languages, at the
    /// smallest window size and at 150 % and 200 %; the labels fit their
    /// columns.
    #[test]
    fn the_page_fits() {
        let _com = crate::sys::com::ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        for lang in [Lang::En, Lang::Tr] {
            for s in [1.0f32, 1.5, 2.0] {
                for small in [true, false] {
                    let (p, area, _) = page(&gfx, lang, s, small);
                    for r in p.all_rects() {
                        assert!(
                            r.x >= area.x
                                && r.y >= area.y
                                && r.right() <= area.right()
                                && r.bottom() <= area.bottom(),
                            "{lang:?} {s} {small}: {r:?} outside {area:?}"
                        );
                    }
                    for (i, k) in ColorKey::ALL.iter().enumerate() {
                        let w = gfx
                            .measure(text_in(lang, k.label_key()), font(s, W_REGULAR))
                            .ceil() as i32;
                        assert!(
                            w <= p.l.labels[i].w,
                            "{lang:?} {s}: {} {w} > {}",
                            k.name(),
                            p.l.labels[i].w
                        );
                    }
                    // The bottom row of controls ends above the buttons'
                    // row of the window.
                    assert!(p.l.combos[5].bottom() <= area.bottom());
                }
            }
        }
    }

    /// The picker and the lists open inside the window.
    #[test]
    fn overlays_stay_in_the_window() {
        let _com = crate::sys::com::ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let a = AppearanceSettings::default();
        for s in [1.0f32, 1.5] {
            let (mut p, _, client) = page(&gfx, Lang::En, s, true);
            p.set_families(vec!["Arial".into(), "Segoe UI".into(), "Tahoma".into()]);
            for i in 0..ColorKey::ALL.len() {
                p.open_picker(&gfx, i, &a);
                let Overlay::Picker(k) = &p.overlay else {
                    panic!("no picker");
                };
                assert!(client.contains(k.rect.x, k.rect.y), "{:?}", k.rect);
                assert!(k.rect.right() <= client.right() && k.rect.bottom() <= client.bottom());
                p.close_overlay();
            }
            for c in Combo::FONTS.into_iter().chain([Combo::Scheme]) {
                p.open_list(&gfx, c, &a);
                let Overlay::List(l) = &p.overlay else {
                    panic!("no list");
                };
                assert!(
                    l.rect.y >= client.y && l.rect.bottom() <= client.bottom(),
                    "{c:?}"
                );
                p.close_overlay();
            }
        }
    }

    /// Picking colours, schemes, sizes and families edits `[appearance]`;
    /// Esc in the picker restores the colour; a colour back at the theme's
    /// own value is no override.
    #[test]
    fn page_commands_edit_the_appearance() {
        let _com = crate::sys::com::ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let (mut p, _, _) = page(&gfx, Lang::En, 1.0, false);
        p.set_families(vec!["Arial".into(), "Calibri".into(), "Segoe UI".into()]);
        let mut a = AppearanceSettings::default();
        // The accent through the hex field.
        p.open_picker(&gfx, 0, &a);
        for ch in "1e88e5".chars() {
            p.char(ch, &mut a);
        }
        assert_eq!(a.light.get("accent").map(String::as_str), Some("#1E88E5"));
        // Esc: back to no override.
        assert_eq!(
            p.key(&gfx, None, VK_ESCAPE, false, &mut a),
            Some(Change::Changed)
        );
        assert!(a.light.is_empty());
        assert!(!p.overlay_open());
        // The theme's own colour typed: still no override.
        p.open_picker(&gfx, 0, &a);
        for ch in "00796B".chars() {
            p.char(ch, &mut a);
        }
        assert!(a.light.is_empty(), "{:?}", a.light);
        p.close_overlay();
        // A scheme, then Reset all.
        p.open_list(&gfx, Combo::Scheme, &a);
        p.key(&gfx, None, VK_DOWN, false, &mut a);
        assert_eq!(
            p.key(&gfx, None, VK_RETURN, false, &mut a),
            Some(Change::Changed)
        );
        assert_eq!(ColorSet::from_table(&a.light), PRESETS[0].colors());
        assert_eq!(p.scheme_name(&a), text_in(Lang::En, PRESETS[0].key));
        assert_eq!(
            p.key(
                &gfx,
                Some(ColorsItem::Button(RESET_ALL)),
                VK_SPACE,
                false,
                &mut a
            ),
            Some(Change::Changed)
        );
        assert!(a.light.is_empty());
        // The dark theme is edited on its own.
        p.key(&gfx, Some(ColorsItem::Theme), VK_RIGHT, false, &mut a);
        assert!(p.editing_dark());
        p.open_list(&gfx, Combo::Scheme, &a);
        p.key(&gfx, None, VK_END, false, &mut a);
        p.key(&gfx, None, VK_RETURN, false, &mut a);
        assert_eq!(ColorSet::from_table(&a.dark), PRESETS[3].colors());
        assert!(a.light.is_empty());
        // Delete on an overridden swatch.
        assert_eq!(
            p.key(&gfx, Some(ColorsItem::Swatch(0)), VK_DELETE, false, &mut a),
            Some(Change::Changed)
        );
        assert!(!a.dark.contains_key("accent"));
        // Sizes and families; typing filters the family list.
        p.open_list(&gfx, Combo::UiSize, &a);
        p.key(&gfx, None, VK_END, false, &mut a);
        p.key(&gfx, None, VK_RETURN, false, &mut a);
        assert_eq!(a.font_scale, 130);
        p.open_list(&gfx, Combo::UiFamily, &a);
        for ch in "cal".chars() {
            p.char(ch, &mut a);
        }
        p.key(&gfx, None, VK_RETURN, false, &mut a);
        assert_eq!(a.font_family, "Calibri");
        p.open_list(&gfx, Combo::ListSize, &a);
        p.key(&gfx, None, VK_DOWN, false, &mut a);
        p.key(&gfx, None, VK_RETURN, false, &mut a);
        assert_eq!(a.playlist_font_size, 7);
        p.open_list(&gfx, Combo::LyricsFamily, &a);
        p.key(&gfx, None, VK_HOME, false, &mut a);
        p.key(&gfx, None, VK_RETURN, false, &mut a);
        assert_eq!(a.lyrics_font_family, "");
        // Import… and Export… are the application's.
        assert_eq!(
            p.key(
                &gfx,
                Some(ColorsItem::Button(EXPORT)),
                VK_RETURN,
                false,
                &mut a
            ),
            Some(Change::Command(PrefsCmd::ExportScheme))
        );
        let scheme = appearance::parse_scheme("[light]\naccent = \"#123456\"\n").expect("ok");
        assert!(p.import(&scheme, &mut a));
        assert_eq!(a.light.get("accent").map(String::as_str), Some("#123456"));
    }

    /// The picker's square and bar set hue / saturation and lightness.
    #[test]
    fn the_picker_drags() {
        let _com = crate::sys::com::ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let (mut p, _, _) = page(&gfx, Lang::En, 1.0, false);
        let mut a = AppearanceSettings::default();
        p.open_picker(&gfx, 0, &a);
        let (sq, bar) = match &p.overlay {
            Overlay::Picker(k) => (k.square, k.bar),
            _ => panic!("no picker"),
        };
        // Top left: hue 0, full saturation → a pure red at the accent's
        // lightness.
        let r = p.mouse_down(&gfx, sq.x, sq.y, &mut a);
        assert!(matches!(r, Some((None, true, Change::Changed))));
        p.drag_to(sq.x, sq.y, &mut a);
        p.mouse_up(sq.x, sq.y, &mut a);
        let c = a
            .light
            .get("accent")
            .and_then(|v| appearance::parse_hex(v))
            .expect("accent set");
        assert!(c.r > 0 && c.g == 0 && c.b == 0, "{c:?}");
        // The bar's right end: white.
        p.mouse_down(&gfx, bar.right() - 1, bar.y + 1, &mut a);
        p.mouse_up(bar.right() - 1, bar.y + 1, &mut a);
        assert_eq!(a.light.get("accent").map(String::as_str), Some("#FFFFFF"));
        // A click outside closes it, keeping the colour.
        p.mouse_down(&gfx, 1, 1, &mut a);
        assert!(!p.overlay_open());
        assert_eq!(a.light.len(), 1);
    }
}

//! Colour schemes (Faz 42): the user's overrides of a curated set of theme
//! colours, per theme, applied where the tokens are built
//! ([`super::theme::resolve`]), and the fonts of Preferences › Colors and
//! Fonts (kept by `sys::fonts`).
//!
//! Twelve base colours can be set ([`ColorKey`]). A token follows the bases
//! it is made from only when one of those bases is overridden; with no
//! override every token keeps its hand-picked value (§7.1, Faz 18), so the
//! default look is unchanged to the pixel. The blend rules
//! (`a.mix(b, k)` = `a`·k + `b`·(1−k)) mirror how the default palette was
//! drawn:
//!
//! - accent `A`: focus rings and checkboxes = `A`; hover = light `A` 87 % over
//!   black, dark `A` 80 % over white; pressed = `A` 63 % (light) / 75 % (dark)
//!   over black; selection = `A` 16 % (light) / 24 % (dark) over the panel;
//!   light row hover = `A` 6 %, light menu hover = `A` 14 % over the panel;
//!   playing text = light the accent hover, dark `A`; slider fill = `A`.
//! - window `W` (caption, menu bar, toolbars, status bar, group bands) and
//!   text `T`: chrome hover = `T` 5 % (light) / 7.5 % (dark) over `W`, pressed
//!   10 % / 14 %, tab hover 4 % / 5 %, disabled text 35 %, slider track 17 % /
//!   14 %; menus = light panel 67 % over `W`, dark `T` 2.5 % over `W`.
//! - panel `P` (lists, panels, dialog boxes): inactive selection = `T` 10 %
//!   (light) / 11 % (dark) over `P`, dark row hover = `T` 5 % over `P`,
//!   scrollbar thumbs = `T` 20 / 30 / 40 % over `P`.
//! - lines `L`: every separator and control border = `L`; soft lines = `L`
//!   50 % over `P`.
//! - secondary text: column headers, menu accelerators, checkbox borders.
//! - selection text, playing track, group headers, slider fill and alternate
//!   rows have no other tokens; unset they follow text / accent (stripes off).

use std::collections::BTreeMap;
use std::sync::RwLock;

use super::tokens::Tokens;
use crate::config::settings::AppearanceSettings;
use crate::geom::Color;

/// The colours a scheme sets.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ColorKey {
    Accent,
    Window,
    Panel,
    AltRow,
    Text,
    TextSecondary,
    Selection,
    SelectionText,
    Playing,
    GroupText,
    Line,
    SliderFill,
}

impl ColorKey {
    /// In the order Preferences shows them.
    pub const ALL: [ColorKey; 12] = [
        ColorKey::Accent,
        ColorKey::Window,
        ColorKey::Panel,
        ColorKey::AltRow,
        ColorKey::Text,
        ColorKey::TextSecondary,
        ColorKey::Selection,
        ColorKey::SelectionText,
        ColorKey::Playing,
        ColorKey::GroupText,
        ColorKey::Line,
        ColorKey::SliderFill,
    ];

    /// The key in `[appearance.light]` / `[appearance.dark]` and scheme files.
    pub fn name(self) -> &'static str {
        match self {
            ColorKey::Accent => "accent",
            ColorKey::Window => "window",
            ColorKey::Panel => "panel",
            ColorKey::AltRow => "alt_row",
            ColorKey::Text => "text",
            ColorKey::TextSecondary => "text_secondary",
            ColorKey::Selection => "selection",
            ColorKey::SelectionText => "selection_text",
            ColorKey::Playing => "playing",
            ColorKey::GroupText => "group_text",
            ColorKey::Line => "line",
            ColorKey::SliderFill => "slider_fill",
        }
    }

    pub fn from_name(name: &str) -> Option<ColorKey> {
        ColorKey::ALL.into_iter().find(|k| k.name() == name)
    }

    /// Locale key of its label in Preferences.
    pub fn label_key(self) -> &'static str {
        match self {
            ColorKey::Accent => "appearance.color.accent",
            ColorKey::Window => "appearance.color.window",
            ColorKey::Panel => "appearance.color.panel",
            ColorKey::AltRow => "appearance.color.alt_row",
            ColorKey::Text => "appearance.color.text",
            ColorKey::TextSecondary => "appearance.color.text_secondary",
            ColorKey::Selection => "appearance.color.selection",
            ColorKey::SelectionText => "appearance.color.selection_text",
            ColorKey::Playing => "appearance.color.playing",
            ColorKey::GroupText => "appearance.color.group_text",
            ColorKey::Line => "appearance.color.line",
            ColorKey::SliderFill => "appearance.color.slider_fill",
        }
    }

    fn index(self) -> usize {
        ColorKey::ALL.iter().position(|&k| k == self).unwrap_or(0)
    }
}

/// The overrides of one theme; `None` = the theme's own colour.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColorSet([Option<Color>; 12]);

impl ColorSet {
    pub fn get(&self, k: ColorKey) -> Option<Color> {
        self.0[k.index()]
    }

    pub fn set(&mut self, k: ColorKey, c: Option<Color>) {
        self.0[k.index()] = c;
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(Option::is_none)
    }

    /// The overridden colours in [`ColorKey::ALL`] order.
    pub fn iter(&self) -> impl Iterator<Item = (ColorKey, Color)> + '_ {
        ColorKey::ALL
            .into_iter()
            .filter_map(|k| self.get(k).map(|c| (k, c)))
    }

    /// From `[appearance.light]`-style text (unknown keys and bad values are
    /// left out: `Settings::load` already warned about them).
    pub fn from_table(t: &BTreeMap<String, String>) -> ColorSet {
        let mut s = ColorSet::default();
        for (name, value) in t {
            if let (Some(k), Some(c)) = (ColorKey::from_name(name), parse_hex(value)) {
                s.set(k, Some(c));
            }
        }
        s
    }

    /// `name = "#RRGGBB"` of each override.
    pub fn to_table(&self) -> BTreeMap<String, String> {
        self.iter()
            .map(|(k, c)| (k.name().to_owned(), to_hex(c)))
            .collect()
    }

    fn from_pairs(pairs: &[(ColorKey, u32)]) -> ColorSet {
        let mut s = ColorSet::default();
        for &(k, v) in pairs {
            s.set(k, Some(Color::hex(v)));
        }
        s
    }
}

/// `#RRGGBB` (the `#` optional, case ignored, spaces around allowed).
pub fn parse_hex(s: &str) -> Option<Color> {
    let s = s.trim();
    let s = s.strip_prefix('#').unwrap_or(s);
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(s, 16).ok().map(Color::hex)
}

/// `#RRGGBB` in capitals.
pub fn to_hex(c: Color) -> String {
    format!("#{:06X}", c.to_rgb())
}

/// The theme's own value of `k` (what a swatch shows without an override)
/// or, on tokens with overrides, the value in use.
pub fn value(t: &Tokens, k: ColorKey) -> Color {
    match k {
        ColorKey::Accent => t.accent,
        ColorKey::Window => t.chrome_bg,
        ColorKey::Panel => t.surface,
        ColorKey::AltRow => t.alt_row.unwrap_or(t.surface),
        ColorKey::Text => t.text,
        ColorKey::TextSecondary => t.text_secondary,
        ColorKey::Selection => t.selection,
        ColorKey::SelectionText => t.selection_text,
        ColorKey::Playing => t.nowplaying_text,
        ColorKey::GroupText => t.group_text,
        ColorKey::Line => t.line,
        ColorKey::SliderFill => t.slider_fill,
    }
}

/// The tokens of `dark`'s theme with `o` applied.
pub fn tokens_with(dark: bool, o: &ColorSet) -> Tokens {
    let mut t = if dark {
        Tokens::dark()
    } else {
        Tokens::light()
    };
    apply(&mut t, o);
    t
}

/// Applies the overrides `o` to the theme tokens `t` (see the module
/// documentation for the rules). Nothing changes when `o` is empty.
pub fn apply(t: &mut Tokens, o: &ColorSet) {
    use ColorKey::*;
    if o.is_empty() {
        return;
    }
    let d = t.dark;
    let set = |k: ColorKey| o.get(k).is_some();
    let any = |ks: &[ColorKey]| ks.iter().any(|&k| set(k));
    let pick = |light: f32, dark: f32| if d { dark } else { light };
    let a = o.get(Accent).unwrap_or(t.accent);
    let w = o.get(Window).unwrap_or(t.chrome_bg);
    let p = o.get(Panel).unwrap_or(t.surface);
    let tx = o.get(Text).unwrap_or(t.text);
    let sec = o.get(TextSecondary).unwrap_or(t.text_secondary);
    let ln = o.get(Line).unwrap_or(t.line);

    if set(Accent) {
        t.accent = a;
        t.focus = a;
        t.focus_on_selection = a;
        t.accent_hover = if d {
            a.mix(Color::WHITE, 0.8)
        } else {
            a.mix(Color::BLACK, 0.87)
        };
        t.accent_pressed = a.mix(Color::BLACK, pick(0.63, 0.75));
    }
    if set(Window) {
        t.caption = w;
        t.menubar_bg = w;
        t.chrome_bg = w;
        t.group_bg = w;
    }
    if set(Panel) {
        t.surface = p;
        t.scroll_track = p;
        if d {
            t.checkbox_tick = p;
        } else {
            t.header_bg = p;
            t.slider_thumb = p;
        }
    }
    if set(Text) {
        t.text = tx;
        t.icon = tx;
        t.tab_hover_text = tx;
        t.menu_accel_hover = tx;
        t.menu_hover_text = tx;
        if d {
            t.header_hover_text = tx;
        }
    }
    if set(TextSecondary) {
        t.text_secondary = sec;
        t.text_header = sec;
        t.checkbox_border = sec;
        t.menu_accel = sec;
        if !d {
            t.header_hover_text = sec;
        }
    }
    if any(&[Text, Window]) {
        let dis = tx.mix(w, 0.35);
        t.text_disabled = dis;
        t.icon_disabled = dis;
        t.hover_chrome = tx.mix(w, pick(0.05, 0.075));
        t.pressed = tx.mix(w, pick(0.10, 0.14));
        t.tab_hover = tx.mix(w, pick(0.04, 0.05));
        t.slider_track = tx.mix(w, pick(0.17, 0.14));
        t.slider_disabled = tx.mix(w, pick(0.22, 0.2));
        if d {
            t.hover_chrome_border = tx.mix(w, 0.12);
            t.pressed_border = tx.mix(w, 0.2);
            t.header_hover = t.hover_chrome;
            t.slider_thumb = tx.mix(w, 0.2);
            t.slider_thumb_border = t.slider_thumb;
            t.control_bg = tx.mix(w, 0.06);
            t.control_hover_bg = t.control_bg;
            t.search_bg = w;
        } else {
            t.hover_chrome_border = t.hover_chrome;
            t.pressed_border = t.pressed;
        }
    }
    if d && any(&[Text, Window]) {
        t.menu_bg = tx.mix(w, 0.025);
        t.header_bg = t.menu_bg;
    }
    if !d && any(&[Text, Panel]) {
        t.header_hover = tx.mix(p, 0.06);
    }
    if !d && any(&[Window, Panel]) {
        t.menu_bg = p.mix(w, 0.67);
        t.control_bg = p.mix(w, 0.8);
        t.control_hover_bg = p.mix(w, 0.25);
        t.search_bg = p.mix(w, 0.5);
    }
    if any(&[Text, Panel]) {
        t.selection_inactive = tx.mix(p, pick(0.10, 0.11));
        t.scroll_thumb = tx.mix(p, 0.2);
        t.scroll_thumb_hover = tx.mix(p, 0.3);
        t.scroll_thumb_drag = tx.mix(p, 0.4);
        if d {
            t.hover_row = tx.mix(p, 0.05);
        }
    }
    if set(Line) {
        t.line = ln;
        t.line_header = ln;
        t.line_toolbar = ln;
        t.menu_separator = ln;
        t.control_border = ln;
        t.menu_border = ln;
        t.control_hover_border = tx.mix(ln, 0.15);
        if !d {
            t.slider_thumb_border = ln;
        }
    }
    if any(&[Line, Panel]) {
        t.line_soft = ln.mix(p, 0.5);
    }
    if any(&[Selection, Accent, Panel]) {
        let sel = o
            .get(Selection)
            .unwrap_or_else(|| a.mix(p, pick(0.16, 0.24)));
        t.selection = sel;
        t.menu_hover = if d { sel } else { a.mix(p, 0.14) };
    }
    if !d && any(&[Accent, Panel]) {
        t.hover_row = a.mix(p, 0.06);
    }
    if any(&[SelectionText, Text]) {
        t.selection_text = o.get(SelectionText).unwrap_or(tx);
    }
    if any(&[Playing, Accent]) {
        t.nowplaying_text = o.get(Playing).unwrap_or(if d { a } else { t.accent_hover });
    }
    if any(&[GroupText, Text]) {
        t.group_text = o.get(GroupText).unwrap_or(tx);
    }
    if any(&[SliderFill, Accent]) {
        t.slider_fill = o.get(SliderFill).unwrap_or(a);
    }
    if let Some(c) = o.get(AltRow) {
        t.alt_row = Some(c);
    }
}

/// The contrast the note under the colours warns about (below 4.5:1): the
/// worst of the main text colours on their backgrounds, as (label key,
/// ratio).
pub fn low_contrast(t: &Tokens) -> Option<(&'static str, f32)> {
    let pairs = [
        ("appearance.pair.text_panel", t.text, t.surface),
        ("appearance.pair.text_window", t.text, t.chrome_bg),
        (
            "appearance.pair.secondary_panel",
            t.text_secondary,
            t.surface,
        ),
        ("appearance.pair.selection", t.selection_text, t.selection),
        ("appearance.pair.playing", t.nowplaying_text, t.surface),
        ("appearance.pair.group", t.group_text, t.surface),
        (
            "appearance.pair.alt_row",
            t.text,
            t.alt_row.unwrap_or(t.surface),
        ),
    ];
    pairs
        .into_iter()
        .map(|(k, fg, bg)| (k, fg.contrast(bg)))
        .filter(|&(_, c)| c < 4.5)
        .min_by(|a, b| a.1.total_cmp(&b.1))
}

/// A built-in scheme for one theme.
pub struct Preset {
    /// Locale key of its name.
    pub key: &'static str,
    pub dark: bool,
    colors: &'static [(ColorKey, u32)],
}

impl Preset {
    pub fn colors(&self) -> ColorSet {
        ColorSet::from_pairs(self.colors)
    }
}

/// The built-in schemes besides each theme's default.
pub const PRESETS: [Preset; 4] = [
    Preset {
        key: "appearance.preset.paper",
        dark: false,
        colors: &[
            (ColorKey::Accent, 0x8C4A2F),
            (ColorKey::Window, 0xEEE8DC),
            (ColorKey::Panel, 0xFBF8F2),
            (ColorKey::AltRow, 0xF4EFE5),
            (ColorKey::Text, 0x2B2620),
            (ColorKey::TextSecondary, 0x5F574D),
            (ColorKey::Line, 0xDBD2C3),
        ],
    },
    Preset {
        key: "appearance.preset.high_contrast",
        dark: false,
        colors: &[
            (ColorKey::Accent, 0x00564C),
            (ColorKey::Window, 0xFFFFFF),
            (ColorKey::Panel, 0xFFFFFF),
            (ColorKey::Text, 0x000000),
            (ColorKey::TextSecondary, 0x2E2E2E),
            (ColorKey::Selection, 0x00564C),
            (ColorKey::SelectionText, 0xFFFFFF),
            (ColorKey::Line, 0x6E6E6E),
        ],
    },
    Preset {
        key: "appearance.preset.graphite",
        dark: true,
        colors: &[
            (ColorKey::Accent, 0x8FB4E8),
            (ColorKey::Window, 0x2B2B2E),
            (ColorKey::Panel, 0x1F1F21),
            (ColorKey::AltRow, 0x252527),
            (ColorKey::Text, 0xD9D9DC),
            (ColorKey::TextSecondary, 0xA3A3A8),
            (ColorKey::Line, 0x3C3C40),
        ],
    },
    Preset {
        key: "appearance.preset.high_contrast",
        dark: true,
        colors: &[
            (ColorKey::Accent, 0xFFD54F),
            (ColorKey::Window, 0x000000),
            (ColorKey::Panel, 0x000000),
            (ColorKey::Text, 0xFFFFFF),
            (ColorKey::TextSecondary, 0xD6D6D6),
            (ColorKey::Selection, 0x4A3F12),
            (ColorKey::SelectionText, 0xFFFFFF),
            (ColorKey::Line, 0x9A9A9A),
        ],
    },
];

/// The presets of one theme.
pub fn presets(dark: bool) -> impl Iterator<Item = &'static Preset> {
    PRESETS.iter().filter(move |p| p.dark == dark)
}

/// The overrides in use, light and dark (`None`: none).
static CURRENT: RwLock<Option<(ColorSet, ColorSet)>> = RwLock::new(None);

/// Sets the overrides for the whole process: tokens built afterwards
/// ([`super::theme::resolve`]) have them. Tests that render leave this alone
/// (they run in parallel); `tests/appearance.rs` sets it in a process of its
/// own.
pub fn set_colors(light: ColorSet, dark: ColorSet) {
    let next = (!(light.is_empty() && dark.is_empty())).then_some((light, dark));
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = next;
}

/// The overrides in use for the light (`dark == false`) or dark theme.
pub fn colors(dark: bool) -> ColorSet {
    CURRENT
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|(l, d)| if dark { d.clone() } else { l.clone() })
        .unwrap_or_default()
}

/// The fonts of `a` for `sys::fonts`.
pub fn font_choice(a: &AppearanceSettings) -> crate::sys::fonts::FontChoice {
    crate::sys::fonts::FontChoice {
        ui: a.font_family.clone(),
        scale_pct: a.font_scale,
        playlist: a.playlist_font_family.clone(),
        playlist_pt: a.playlist_font_size,
        lyrics: a.lyrics_font_family.clone(),
        mono: a.mono_font_family.clone(),
    }
}

/// Makes `a` the appearance of the whole process (colours and fonts); the
/// caller rebuilds its tokens and layout. Whether anything changed.
pub fn install(a: &AppearanceSettings) -> bool {
    let next = (
        ColorSet::from_table(&a.light),
        ColorSet::from_table(&a.dark),
    );
    let fonts = font_choice(a);
    let changed = (colors(false), colors(true)) != next || crate::sys::fonts::current() != fonts;
    set_colors(next.0, next.1);
    crate::sys::fonts::set(fonts);
    changed
}

/// The text of a scheme file (Preferences › Export…): the overrides of each
/// theme that has some.
pub fn scheme_text(light: &ColorSet, dark: &ColorSet) -> String {
    let mut s = String::from("# Lorem colour scheme\n");
    for (name, set) in [("light", light), ("dark", dark)] {
        if set.is_empty() {
            continue;
        }
        s.push_str(&format!("\n[{name}]\n"));
        for (k, c) in set.iter() {
            s.push_str(&format!("{} = \"{}\"\n", k.name(), to_hex(c)));
        }
    }
    s
}

/// A scheme file read back: the themes it has (`None`: not in the file) and
/// how many entries were left out (unknown names, bad colours).
#[derive(Clone, Debug, PartialEq)]
pub struct Scheme {
    pub light: Option<ColorSet>,
    pub dark: Option<ColorSet>,
    pub skipped: usize,
}

/// Reads a scheme file (`[light]` and / or `[dark]` tables of `name =
/// "#RRGGBB"`); `Err` when it is not TOML or has neither table.
pub fn parse_scheme(text: &str) -> Result<Scheme, String> {
    let doc: toml::Table = toml::from_str(text).map_err(|e| e.message().to_owned())?;
    let mut skipped = 0;
    let mut read = |name: &str| -> Option<ColorSet> {
        let table = doc.get(name)?.as_table()?;
        let mut set = ColorSet::default();
        for (k, v) in table {
            match (ColorKey::from_name(k), v.as_str().and_then(parse_hex)) {
                (Some(k), Some(c)) => set.set(k, Some(c)),
                _ => skipped += 1,
            }
        }
        Some(set)
    };
    let light = read("light");
    let dark = read("dark");
    skipped += doc.keys().filter(|k| *k != "light" && *k != "dark").count();
    if light.is_none() && dark.is_none() {
        return Err("no [light] or [dark] table".into());
    }
    Ok(Scheme {
        light,
        dark,
        skipped,
    })
}

/// Hue (0..360), saturation and lightness (0..=1) of `c`.
pub fn to_hsl(c: Color) -> (f32, f32, f32) {
    let r = c.r as f32 / 255.0;
    let g = c.g as f32 / 255.0;
    let b = c.b as f32 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let delta = max - min;
    if delta <= f32::EPSILON {
        return (0.0, 0.0, l);
    }
    let s = delta / (1.0 - (2.0 * l - 1.0).abs()).max(f32::EPSILON);
    let h = if max == r {
        60.0 * ((g - b) / delta).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / delta + 2.0)
    } else {
        60.0 * ((r - g) / delta + 4.0)
    };
    (h, s.clamp(0.0, 1.0), l)
}

/// The colour of hue `h` (degrees), saturation `s` and lightness `l`.
pub fn from_hsl(h: f32, s: f32, l: f32) -> Color {
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (hp.rem_euclid(2.0) - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let ch = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    Color::rgb(ch(r), ch(g), ch(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No override: the tokens are the theme's own, field by field.
    #[test]
    fn no_override_changes_nothing() {
        for dark in [false, true] {
            let base = if dark {
                Tokens::dark()
            } else {
                Tokens::light()
            };
            assert_eq!(tokens_with(dark, &ColorSet::default()), base);
            assert_eq!(base.alt_row, None);
            assert_eq!(base.group_text, base.text);
            assert_eq!(base.slider_fill, base.accent);
        }
    }

    /// An accent override: the accent family follows; text and backgrounds
    /// keep their colours.
    #[test]
    fn accent_override_derives_its_family() {
        let mut o = ColorSet::default();
        o.set(ColorKey::Accent, Some(Color::hex(0x1E88E5)));
        let l = tokens_with(false, &o);
        let base = Tokens::light();
        assert_eq!(l.accent, Color::hex(0x1E88E5));
        assert_eq!(l.focus, l.accent);
        assert_eq!(l.slider_fill, l.accent);
        assert_eq!(l.accent_hover, l.accent.mix(Color::BLACK, 0.87));
        assert_eq!(l.selection, l.accent.mix(base.surface, 0.16));
        assert_eq!(l.hover_row, l.accent.mix(base.surface, 0.06));
        assert_eq!(l.menu_hover, l.accent.mix(base.surface, 0.14));
        assert_eq!(l.nowplaying_text, l.accent_hover);
        assert_eq!(
            (l.text, l.surface, l.chrome_bg, l.line),
            (base.text, base.surface, base.chrome_bg, base.line)
        );
        let d = tokens_with(true, &o);
        assert_eq!(d.accent_hover, d.accent.mix(Color::WHITE, 0.8));
        assert_eq!(d.selection, d.accent.mix(Tokens::dark().surface, 0.24));
        assert_eq!(d.menu_hover, d.selection);
        assert_eq!(d.nowplaying_text, d.accent);
        // The dark row hover does not come from the accent.
        assert_eq!(d.hover_row, Tokens::dark().hover_row);
    }

    /// The default accent run through the rules lands near the hand-picked
    /// values (the rules are the palette's own).
    #[test]
    fn rules_match_the_palette() {
        let close = |a: Color, b: Color| {
            (a.r as i32 - b.r as i32).abs() <= 6
                && (a.g as i32 - b.g as i32).abs() <= 6
                && (a.b as i32 - b.b as i32).abs() <= 6
        };
        for dark in [false, true] {
            let base = if dark {
                Tokens::dark()
            } else {
                Tokens::light()
            };
            let mut o = ColorSet::default();
            for k in ColorKey::ALL {
                if k != ColorKey::AltRow {
                    o.set(k, Some(value(&base, k)));
                }
            }
            let t = tokens_with(dark, &o);
            for (name, a, b) in [
                ("accent_hover", t.accent_hover, base.accent_hover),
                ("accent_pressed", t.accent_pressed, base.accent_pressed),
                ("selection", t.selection, base.selection),
                ("hover_chrome", t.hover_chrome, base.hover_chrome),
                ("pressed", t.pressed, base.pressed),
                ("menu_bg", t.menu_bg, base.menu_bg),
                (
                    "selection_inactive",
                    t.selection_inactive,
                    base.selection_inactive,
                ),
                ("hover_row", t.hover_row, base.hover_row),
                ("slider_track", t.slider_track, base.slider_track),
            ] {
                assert!(close(a, b), "{dark} {name}: {} vs {}", to_hex(a), to_hex(b));
            }
        }
    }

    /// Explicit overrides win over the derived values; the stripes appear
    /// only when set.
    #[test]
    fn explicit_overrides_win() {
        let mut o = ColorSet::default();
        o.set(ColorKey::Accent, Some(Color::hex(0x00FF00)));
        o.set(ColorKey::Selection, Some(Color::hex(0x112233)));
        o.set(ColorKey::Playing, Some(Color::hex(0x445566)));
        o.set(ColorKey::SliderFill, Some(Color::hex(0x778899)));
        o.set(ColorKey::GroupText, Some(Color::hex(0xAABBCC)));
        o.set(ColorKey::AltRow, Some(Color::hex(0xF8F8F8)));
        let t = tokens_with(false, &o);
        assert_eq!(t.selection, Color::hex(0x112233));
        assert_eq!(t.nowplaying_text, Color::hex(0x445566));
        assert_eq!(t.slider_fill, Color::hex(0x778899));
        assert_eq!(t.group_text, Color::hex(0xAABBCC));
        assert_eq!(t.alt_row, Some(Color::hex(0xF8F8F8)));
        for k in [
            ColorKey::Selection,
            ColorKey::Playing,
            ColorKey::SliderFill,
            ColorKey::GroupText,
            ColorKey::AltRow,
        ] {
            assert_eq!(Some(value(&t, k)), o.get(k));
        }
    }

    #[test]
    fn hex_parses_and_prints() {
        assert_eq!(parse_hex("#00796B"), Some(Color::hex(0x00796B)));
        assert_eq!(parse_hex(" 00796b "), Some(Color::hex(0x00796B)));
        for bad in ["", "#", "#12345", "#1234567", "#GG0000", "red", "#12 456"] {
            assert_eq!(parse_hex(bad), None, "{bad}");
        }
        assert_eq!(to_hex(Color::hex(0x0a0b0c)), "#0A0B0C");
        let mut t = BTreeMap::new();
        t.insert("accent".to_owned(), "#123456".to_owned());
        t.insert("nope".to_owned(), "#123456".to_owned());
        t.insert("text".to_owned(), "oops".to_owned());
        let s = ColorSet::from_table(&t);
        assert_eq!(s.iter().count(), 1);
        assert_eq!(
            s.to_table().get("accent").map(String::as_str),
            Some("#123456")
        );
    }

    /// WCAG ratios: black on white is 21:1; the default palettes pass.
    #[test]
    fn contrast_is_checked() {
        assert!((Color::BLACK.contrast(Color::WHITE) - 21.0).abs() < 0.01);
        assert_eq!(low_contrast(&Tokens::light()), None);
        assert_eq!(low_contrast(&Tokens::dark()), None);
        let mut o = ColorSet::default();
        o.set(ColorKey::Text, Some(Color::hex(0xB0B0B0)));
        let (key, ratio) = low_contrast(&tokens_with(false, &o)).expect("warned");
        assert!(key.starts_with("appearance.pair."), "{key}");
        assert!(ratio < 4.5);
        // Only the worst pair is named: dark text on a dark grey window.
        let mut o = ColorSet::default();
        o.set(ColorKey::Window, Some(Color::hex(0x5A5A5A)));
        let (key, _) = low_contrast(&tokens_with(false, &o)).expect("warned");
        assert_eq!(key, "appearance.pair.text_window");
    }

    /// Every preset reaches 4.5:1 on every text pair the widgets draw.
    #[test]
    fn presets_pass_the_contrast_check() {
        assert_eq!(presets(false).count(), 2);
        assert_eq!(presets(true).count(), 2);
        for p in &PRESETS {
            let t = tokens_with(p.dark, &p.colors());
            assert_eq!(low_contrast(&t), None, "{}", p.key);
            for (fg_name, fg, bg_name, bg) in t.text_pairs() {
                let c = fg.contrast(bg);
                assert!(
                    c >= 4.5,
                    "{} ({}): {fg_name} {} on {bg_name} {} is {c:.2}:1",
                    p.key,
                    if p.dark { "dark" } else { "light" },
                    to_hex(fg),
                    to_hex(bg)
                );
            }
        }
    }

    #[test]
    fn scheme_files_round_trip() {
        let light = PRESETS[0].colors();
        let dark = PRESETS[3].colors();
        let text = scheme_text(&light, &dark);
        let s = parse_scheme(&text).expect("parses");
        assert_eq!(s.light.as_ref(), Some(&light));
        assert_eq!(s.dark.as_ref(), Some(&dark));
        assert_eq!(s.skipped, 0);
        let s = parse_scheme("[dark]\naccent = \"#FF0000\"\nfoo = \"#00FF00\"\ntext = 3\n")
            .expect("parses");
        assert_eq!(s.light, None);
        assert_eq!(s.skipped, 2);
        assert_eq!(
            s.dark.and_then(|d| d.get(ColorKey::Accent)),
            Some(Color::hex(0xFF0000))
        );
        assert!(parse_scheme("accent = 1").is_err());
        assert!(parse_scheme("[[x").is_err());
        assert_eq!(
            scheme_text(&ColorSet::default(), &ColorSet::default())
                .lines()
                .count(),
            1
        );
    }

    #[test]
    fn hsl_round_trips() {
        for v in [
            0x00796B, 0x4DB6AC, 0xFF0000, 0x123456, 0xFFFFFF, 0x000000, 0x808080,
        ] {
            let c = Color::hex(v);
            let (h, s, l) = to_hsl(c);
            assert_eq!(from_hsl(h, s, l), c, "{v:06X}");
        }
        assert_eq!(from_hsl(120.0, 1.0, 0.5), Color::hex(0x00FF00));
        assert_eq!(from_hsl(480.0, 1.0, 0.5), Color::hex(0x00FF00));
    }
}

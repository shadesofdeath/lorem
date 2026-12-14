//! Theme tokens (§7.1). Colours only; layouts decide structure and sizes.
//!
//! Both themes share one design language: neutral cool greys, a single teal
//! accent family, selection as an accent tint with the normal text colour, a
//! 1 px solid accent focus rectangle and the playing row marked by accent text.
//! The dark column is §7.1's; the light column was redesigned to mirror it
//! (Faz 18, user request): its accent is a fixed teal and no longer follows
//! `COLOR_HIGHLIGHT`.

use crate::geom::Color;

#[derive(Clone, Debug, PartialEq)]
pub struct Tokens {
    pub dark: bool,
    pub caption: Color,
    pub menubar_bg: Color,
    pub chrome_bg: Color,
    pub surface: Color,
    pub header_bg: Color,
    pub group_bg: Color,
    pub text: Color,
    pub text_secondary: Color,
    pub text_header: Color,
    pub text_disabled: Color,
    pub icon: Color,
    pub icon_disabled: Color,
    pub line: Color,
    pub line_header: Color,
    pub line_soft: Color,
    pub line_toolbar: Color,
    pub accent: Color,
    pub accent_hover: Color,
    pub accent_pressed: Color,
    pub selection: Color,
    pub selection_text: Color,
    pub selection_inactive: Color,
    /// Focus rectangle colour on unselected rows.
    pub focus: Color,
    /// Focus rectangle colour on selected rows.
    pub focus_on_selection: Color,
    /// Dotted focus rectangle (classic style); both themes now draw it solid.
    pub focus_dotted: bool,
    pub hover_row: Color,
    pub hover_chrome: Color,
    pub hover_chrome_border: Color,
    pub pressed: Color,
    pub pressed_border: Color,
    pub header_hover: Color,
    pub header_hover_text: Color,
    pub control_bg: Color,
    pub control_border: Color,
    pub control_hover_bg: Color,
    pub control_hover_border: Color,
    pub search_bg: Color,
    pub slider_track: Color,
    /// Disabled slider: the thumb's dot (and, for the seekbar, the track only).
    pub slider_disabled: Color,
    /// Outer disc of the round slider thumb.
    pub slider_thumb: Color,
    /// 1 px ring around the thumb's disc.
    pub slider_thumb_border: Color,
    /// `None` = background unchanged.
    pub nowplaying_bg: Option<Color>,
    pub nowplaying_text: Color,
    pub menu_bg: Color,
    pub menu_border: Color,
    pub menu_hover: Color,
    pub menu_accel: Color,
    pub menu_accel_hover: Color,
    pub menu_separator: Color,
    pub tab_hover: Color,
    pub tab_hover_text: Color,
    pub scroll_track: Color,
    pub scroll_thumb: Color,
    pub scroll_thumb_hover: Color,
    pub scroll_thumb_drag: Color,
    pub checkbox_border: Color,
    pub checkbox_tick: Color,
    /// Text on hovered menu items (light: same as text).
    pub menu_hover_text: Color,
    /// Background of every other playlist row; `None` = no stripes (the
    /// default; Faz 42 colour schemes may set it).
    pub alt_row: Option<Color>,
    /// Playlist group header titles (default: `text`).
    pub group_text: Color,
    /// The filled part of sliders: seekbar, volume, dialogs (default: `accent`).
    pub slider_fill: Color,
}

/// The light theme's accent (teal 700; the dark theme's `#4DB6AC` is teal 300).
pub const LIGHT_ACCENT: Color = Color::hex(0x00796B);
/// The dark theme's accent (§7.1).
pub const DARK_ACCENT: Color = Color::hex(0x4DB6AC);

impl Tokens {
    /// Light theme: neutral cool greys and the fixed teal accent.
    pub fn light() -> Tokens {
        let accent = LIGHT_ACCENT;
        let text = Color::hex(0x1B1C1F);
        let secondary = Color::hex(0x63666D);
        Tokens {
            dark: false,
            caption: Color::hex(0xF3F4F6),
            menubar_bg: Color::hex(0xF3F4F6),
            chrome_bg: Color::hex(0xF3F4F6),
            surface: Color::hex(0xFFFFFF),
            header_bg: Color::hex(0xFFFFFF),
            group_bg: Color::hex(0xF3F4F6),
            text,
            text_secondary: secondary,
            text_header: Color::hex(0x5C5F66),
            text_disabled: Color::hex(0xA2A5AB),
            icon: Color::hex(0x2B2D31),
            icon_disabled: Color::hex(0xA2A5AB),
            line: Color::hex(0xDCDDE1),
            line_header: Color::hex(0xE6E7EA),
            line_soft: Color::hex(0xEDEEF0),
            line_toolbar: Color::hex(0xD1D3D8),
            accent,
            accent_hover: Color::hex(0x00695C),
            accent_pressed: Color::hex(0x004D40),
            // Accent 16 % over the white surface, with the normal text colour.
            selection: Color::hex(0xD6EAE7),
            selection_text: text,
            selection_inactive: Color::hex(0xE6E8EB),
            focus: accent,
            focus_on_selection: accent,
            focus_dotted: false,
            // Accent 6 % over white.
            hover_row: Color::hex(0xF0F7F6),
            hover_chrome: Color::hex(0xE9EAEC),
            hover_chrome_border: Color::hex(0xE9EAEC),
            pressed: Color::hex(0xDDDFE2),
            pressed_border: Color::hex(0xDDDFE2),
            header_hover: Color::hex(0xEFF0F2),
            header_hover_text: Color::hex(0x5C5F66),
            control_bg: Color::hex(0xFDFDFD),
            control_border: Color::hex(0xD1D4D9),
            control_hover_bg: Color::hex(0xF6F7F8),
            control_hover_border: Color::hex(0xBFC3C9),
            search_bg: Color::hex(0xF7F8FA),
            slider_track: Color::hex(0xC9CCD1),
            slider_disabled: Color::hex(0xB9BCC2),
            slider_thumb: Color::hex(0xFFFFFF),
            slider_thumb_border: Color::hex(0xD1D4D9),
            nowplaying_bg: None,
            // A deeper shade of the accent: 4.5:1 on the inactive selection too.
            nowplaying_text: Color::hex(0x00695C),
            menu_bg: Color::hex(0xFBFBFC),
            menu_border: Color::hex(0xD1D4D9),
            // Accent 14 % over white.
            menu_hover: Color::hex(0xDBECEA),
            menu_accel: secondary,
            menu_accel_hover: text,
            menu_separator: Color::hex(0xDCDDE1),
            tab_hover: Color::hex(0xEAEBEE),
            tab_hover_text: text,
            scroll_track: Color::hex(0xFFFFFF),
            scroll_thumb: Color::hex(0xC4C7CC),
            scroll_thumb_hover: Color::hex(0xA9ADB3),
            scroll_thumb_drag: Color::hex(0x8A8E95),
            checkbox_border: secondary,
            checkbox_tick: Color::hex(0xFFFFFF),
            menu_hover_text: text,
            alt_row: None,
            group_text: text,
            slider_fill: accent,
        }
    }

    pub fn dark() -> Tokens {
        let accent = DARK_ACCENT;
        Tokens {
            dark: true,
            caption: Color::hex(0x222327),
            menubar_bg: Color::hex(0x222327),
            chrome_bg: Color::hex(0x222327),
            surface: Color::hex(0x1A1B1E),
            header_bg: Color::hex(0x26272B),
            group_bg: Color::hex(0x222327),
            text: Color::hex(0xC2C3C7),
            text_secondary: Color::hex(0x909299),
            text_header: Color::hex(0x909299),
            text_disabled: Color::hex(0x55575D),
            icon: Color::hex(0xC2C3C7),
            icon_disabled: Color::hex(0x55575D),
            line: Color::hex(0x33353A),
            line_header: Color::hex(0x33353A),
            line_soft: Color::hex(0x26272B),
            line_toolbar: Color::hex(0x3A3C41),
            accent,
            accent_hover: Color::hex(0x71C5BD),
            accent_pressed: Color::hex(0x3A8981),
            selection: Color::hex(0x264040),
            selection_text: Color::hex(0xC2C3C7),
            selection_inactive: Color::hex(0x2C2E33),
            focus: accent,
            focus_on_selection: accent,
            focus_dotted: false,
            hover_row: Color::hex(0x23252A),
            hover_chrome: Color::hex(0x2E3035),
            hover_chrome_border: Color::hex(0x3A3C41),
            pressed: Color::hex(0x383A40),
            pressed_border: Color::hex(0x45474D),
            header_hover: Color::hex(0x2E3035),
            header_hover_text: Color::hex(0xC2C3C7),
            control_bg: Color::hex(0x2B2D31),
            control_border: Color::hex(0x3A3C41),
            control_hover_bg: Color::hex(0x2B2D31),
            control_hover_border: Color::hex(0x55575D),
            search_bg: Color::hex(0x222327),
            slider_track: Color::hex(0x3A3C42),
            slider_disabled: Color::hex(0x45474D),
            slider_thumb: Color::hex(0x45474D),
            slider_thumb_border: Color::hex(0x45474D),
            nowplaying_bg: None,
            nowplaying_text: accent,
            menu_bg: Color::hex(0x26272B),
            menu_border: Color::hex(0x3A3C41),
            menu_hover: Color::hex(0x264040),
            menu_accel: Color::hex(0x909299),
            menu_accel_hover: Color::hex(0xC2C3C7),
            menu_separator: Color::hex(0x3A3C41),
            tab_hover: Color::hex(0x2A2C31),
            tab_hover_text: Color::hex(0xC2C3C7),
            scroll_track: Color::hex(0x1A1B1E),
            scroll_thumb: Color::hex(0x3A3C42),
            scroll_thumb_hover: Color::hex(0x4A4C53),
            scroll_thumb_drag: Color::hex(0x55575D),
            checkbox_border: Color::hex(0x909299),
            checkbox_tick: Color::hex(0x1A1B1E),
            menu_hover_text: Color::hex(0xC2C3C7),
            alt_row: None,
            group_text: Color::hex(0xC2C3C7),
            slider_fill: accent,
        }
    }

    /// Every (text colour, background) pair the widgets draw, with names, for
    /// the contrast check (§7.1: at least 4.5:1). Disabled text is exempt
    /// (WCAG 1.4.3).
    pub fn text_pairs(&self) -> Vec<(&'static str, Color, &'static str, Color)> {
        let mut v = vec![
            // Rows, panels, tabs, menus, dialogs.
            ("text", self.text, "surface", self.surface),
            ("text", self.text, "chrome.bg", self.chrome_bg),
            ("text", self.text, "header.bg", self.header_bg),
            ("text", self.text, "group.bg", self.group_bg),
            ("text", self.text, "menubar.bg", self.menubar_bg),
            ("text", self.text, "hover.chrome", self.hover_chrome),
            ("text", self.text, "pressed", self.pressed),
            ("text", self.text, "menu.bg", self.menu_bg),
            ("text", self.text, "control.bg", self.control_bg),
            ("text", self.text, "control.hover", self.control_hover_bg),
            ("text", self.text, "search.bg", self.search_bg),
            ("text", self.text, "hover.row", self.hover_row),
            (
                "text",
                self.text,
                "selection.inactive",
                self.selection_inactive,
            ),
            (
                "selection.text",
                self.selection_text,
                "selection",
                self.selection,
            ),
            (
                "menu.hover.text",
                self.menu_hover_text,
                "menu.hover",
                self.menu_hover,
            ),
            (
                "tab.hover.text",
                self.tab_hover_text,
                "tab.hover",
                self.tab_hover,
            ),
            // Secondary text: property names, # / duration, tree counts,
            // B's inactive tabs, the status bar's progress, hints.
            (
                "text.secondary",
                self.text_secondary,
                "surface",
                self.surface,
            ),
            (
                "text.secondary",
                self.text_secondary,
                "chrome.bg",
                self.chrome_bg,
            ),
            (
                "text.secondary",
                self.text_secondary,
                "hover.row",
                self.hover_row,
            ),
            ("text.header", self.text_header, "header.bg", self.header_bg),
            (
                "header.hover.text",
                self.header_hover_text,
                "header.hover",
                self.header_hover,
            ),
            ("menu.accel", self.menu_accel, "menu.bg", self.menu_bg),
            (
                "menu.accel.hover",
                self.menu_accel_hover,
                "menu.hover",
                self.menu_hover,
            ),
            // The playing row (Semibold) and accent-coloured text: the synced
            // lyrics line, the update notice in the status bar.
            ("nowplaying", self.nowplaying_text, "surface", self.surface),
            (
                "nowplaying",
                self.nowplaying_text,
                "selection.inactive",
                self.selection_inactive,
            ),
            ("accent", self.accent, "surface", self.surface),
            ("accent", self.accent, "chrome.bg", self.chrome_bg),
            (
                "accent.hover",
                self.accent_hover,
                "chrome.bg",
                self.chrome_bg,
            ),
        ];
        if let Some(bg) = self.nowplaying_bg {
            v.push(("nowplaying", self.nowplaying_text, "nowplaying.bg", bg));
        }
        if self.dark {
            // Dark: the playing + selected row keeps the accent text.
            v.push((
                "nowplaying",
                self.nowplaying_text,
                "selection",
                self.selection,
            ));
        } else {
            // Light: a pressed column header keeps `text.header`, B's secondary
            // columns keep `text.secondary` on an inactive selection.
            v.push(("text.header", self.text_header, "pressed", self.pressed));
            v.push((
                "text.secondary",
                self.text_secondary,
                "selection.inactive",
                self.selection_inactive,
            ));
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §7.1: every text colour reaches 4.5:1 against every background it is
    /// drawn on, in both themes.
    #[test]
    fn contrast_of_every_text_pair() {
        for t in [Tokens::light(), Tokens::dark()] {
            for (fg_name, fg, bg_name, bg) in t.text_pairs() {
                let c = fg.contrast(bg);
                assert!(
                    c >= 4.5,
                    "{} theme: {fg_name} #{:06X} on {bg_name} #{:06X} is {c:.2}:1",
                    if t.dark { "dark" } else { "light" },
                    fg.to_rgb(),
                    bg.to_rgb()
                );
            }
        }
    }

    /// Known shortfall of the (unchanged) dark column: `text.secondary` on
    /// `selection.inactive` (B's # / duration and the tree's counts on an
    /// inactive selection) is 4.37:1, so the list and the tree draw `text`
    /// there (`listview::row_colors`, `tree::draw`).
    #[test]
    fn dark_secondary_on_inactive_selection_is_documented() {
        let t = Tokens::dark();
        let c = t.text_secondary.contrast(t.selection_inactive);
        assert!((4.3..4.5).contains(&c), "{c}");
        assert!(t.text.contrast(t.selection_inactive) >= 4.5);
    }

    #[test]
    fn selections_are_accent_tints() {
        let d = Tokens::dark();
        assert_eq!(d.accent.mix(d.surface, 0.24), d.selection);
        let l = Tokens::light();
        assert_eq!(l.accent.mix(l.surface, 0.16), l.selection);
        assert_eq!(l.accent.mix(l.surface, 0.06), l.hover_row);
        assert_eq!(l.accent.mix(l.surface, 0.14), l.menu_hover);
    }

    /// One accent family per theme: the light theme no longer draws Windows
    /// blue anywhere, the dark one keeps §7.1.
    #[test]
    fn light_theme_has_no_classic_blues() {
        let l = Tokens::light();
        let blues = [
            0x0078D7, 0x005FB8, 0x004C93, 0xE5F3FF, 0xCCE8FF, 0x99D1FF, 0x91C9F7,
        ];
        let all = [
            l.accent,
            l.accent_hover,
            l.accent_pressed,
            l.selection,
            l.hover_row,
            l.hover_chrome,
            l.pressed,
            l.pressed_border,
            l.header_hover,
            l.control_hover_border,
            l.menu_hover,
            l.tab_hover,
            l.focus,
        ];
        for c in all {
            assert!(!blues.contains(&c.to_rgb()), "#{:06X}", c.to_rgb());
        }
        assert!(l.nowplaying_bg.is_none());
        assert!(!l.focus_dotted);
        assert_eq!(Tokens::dark().accent, DARK_ACCENT);
    }
}

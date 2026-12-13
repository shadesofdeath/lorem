//! Theme tokens (§7.1). Colours only; layouts decide structure and sizes.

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
    /// Light theme draws a dotted focus rectangle, dark a solid one.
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
    pub slider_disabled: Color,
    /// `None` = background unchanged (dark theme).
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
}

pub const DEFAULT_ACCENT: Color = Color::hex(0x0078D7);

impl Tokens {
    /// Light theme; `accent` comes from `GetSysColor(COLOR_HIGHLIGHT)` at run time.
    pub fn light(accent: Color) -> Tokens {
        Tokens {
            dark: false,
            caption: Color::hex(0xFFFFFF),
            menubar_bg: Color::hex(0xFFFFFF),
            chrome_bg: Color::hex(0xF0F0F0),
            surface: Color::hex(0xFFFFFF),
            header_bg: Color::hex(0xFFFFFF),
            group_bg: Color::hex(0xF7F7F7),
            text: Color::hex(0x000000),
            text_secondary: Color::hex(0x6D6D6D),
            text_header: Color::hex(0x4C607A),
            text_disabled: Color::hex(0xA0A0A0),
            icon: Color::hex(0x1F1F1F),
            icon_disabled: Color::hex(0xA0A0A0),
            line: Color::hex(0xD9D9D9),
            line_header: Color::hex(0xE5E5E5),
            line_soft: Color::hex(0xEBEBEB),
            line_toolbar: Color::hex(0xC8C8C8),
            accent,
            accent_hover: Color::hex(0x005FB8),
            accent_pressed: Color::hex(0x004C93),
            selection: accent,
            selection_text: Color::hex(0xFFFFFF),
            selection_inactive: Color::hex(0xD9D9D9),
            focus: Color::hex(0x000000),
            focus_on_selection: Color::hex(0xFFFFFF),
            focus_dotted: true,
            hover_row: Color::hex(0xE5F3FF),
            hover_chrome: Color::hex(0xE5F3FF),
            hover_chrome_border: Color::hex(0xCCE8FF),
            pressed: Color::hex(0xCCE8FF),
            pressed_border: Color::hex(0x99D1FF),
            header_hover: Color::hex(0xD9EBF9),
            header_hover_text: Color::hex(0x4C607A),
            control_bg: Color::hex(0xE1E1E1),
            control_border: Color::hex(0xADADAD),
            control_hover_bg: Color::hex(0xE5F1FB),
            control_hover_border: Color::hex(0x0078D7),
            search_bg: Color::hex(0xE1E1E1),
            slider_track: Color::hex(0xB4B4B4),
            slider_disabled: Color::hex(0xC2C2C2),
            nowplaying_bg: Some(Color::hex(0xFFFFE1)),
            nowplaying_text: Color::hex(0x000000),
            menu_bg: Color::hex(0xF2F2F2),
            menu_border: Color::hex(0xCCCCCC),
            menu_hover: Color::hex(0x91C9F7),
            menu_accel: Color::hex(0x5F5F5F),
            menu_accel_hover: Color::hex(0x000000),
            menu_separator: Color::hex(0xCCCCCC),
            tab_hover: Color::hex(0xE5F3FF),
            tab_hover_text: Color::hex(0x000000),
            scroll_track: Color::hex(0xF0F0F0),
            scroll_thumb: Color::hex(0xCDCDCD),
            scroll_thumb_hover: Color::hex(0xA6A6A6),
            scroll_thumb_drag: Color::hex(0x606060),
            checkbox_border: Color::hex(0x333333),
            checkbox_tick: Color::hex(0xFFFFFF),
            menu_hover_text: Color::hex(0x000000),
        }
    }

    pub fn dark() -> Tokens {
        let accent = Color::hex(0x4DB6AC);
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
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §7.1: every text colour reaches 4.5:1 against its background
    /// (rounded to one decimal: white on #0078D7 is 4.499).
    #[test]
    fn contrast_of_primary_text() {
        let ok = |a: Color, b: Color| (a.contrast(b) * 10.0).round() / 10.0 >= 4.5;
        for t in [Tokens::light(DEFAULT_ACCENT), Tokens::dark()] {
            assert!(ok(t.text, t.surface), "text/surface");
            assert!(ok(t.text_secondary, t.surface), "secondary/surface");
            assert!(ok(t.text, t.chrome_bg), "text/chrome");
            assert!(ok(t.selection_text, t.selection), "selection");
            assert!(ok(t.text_header, t.header_bg), "header");
        }
    }

    #[test]
    fn dark_selection_is_accent_mix() {
        let t = Tokens::dark();
        assert_eq!(t.accent.mix(t.surface, 0.24), t.selection);
    }
}

//! Theme selection: Follow system / Light / Dark (§5.3 "Tema takibi").

use super::tokens::{Tokens, DEFAULT_ACCENT};
use crate::geom::Color;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ThemeMode::System => "system",
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
        }
    }

    pub fn parse(s: &str) -> Option<ThemeMode> {
        match s.trim().to_ascii_lowercase().as_str() {
            "system" | "auto" => Some(ThemeMode::System),
            "light" => Some(ThemeMode::Light),
            "dark" => Some(ThemeMode::Dark),
            _ => None,
        }
    }
}

/// System inputs for theme resolution (read from the registry at run time,
/// fixed values in snapshots and tests).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct SystemTheme {
    pub apps_light: bool,
    pub highlight: Color,
}

impl Default for SystemTheme {
    fn default() -> SystemTheme {
        SystemTheme {
            apps_light: true,
            highlight: DEFAULT_ACCENT,
        }
    }
}

impl SystemTheme {
    pub fn read() -> SystemTheme {
        SystemTheme {
            apps_light: crate::sys::registry::apps_use_light_theme(),
            highlight: crate::sys::registry::highlight_color(),
        }
    }
}

/// Resolves the effective tokens. The light accent comes from `COLOR_HIGHLIGHT`;
/// a missing or unusable value falls back to `#0078D7`.
pub fn resolve(mode: ThemeMode, sys: SystemTheme) -> Tokens {
    let dark = match mode {
        ThemeMode::System => !sys.apps_light,
        ThemeMode::Light => false,
        ThemeMode::Dark => true,
    };
    if dark {
        Tokens::dark()
    } else {
        let accent = if sys.highlight.contrast(Color::WHITE) >= 4.5 {
            sys.highlight
        } else {
            DEFAULT_ACCENT
        };
        Tokens::light(accent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution() {
        let sys = SystemTheme {
            apps_light: false,
            highlight: Color::hex(0x0078D7),
        };
        assert!(resolve(ThemeMode::System, sys).dark);
        assert!(!resolve(ThemeMode::Light, sys).dark);
        let pale = SystemTheme {
            apps_light: true,
            highlight: Color::hex(0xFFFF00),
        };
        assert_eq!(resolve(ThemeMode::System, pale).accent, DEFAULT_ACCENT);
        assert_eq!(ThemeMode::parse("Dark"), Some(ThemeMode::Dark));
    }
}

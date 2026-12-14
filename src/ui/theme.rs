//! Theme selection: Follow system / Light / Dark (§5.3 "Tema takibi").

use super::tokens::Tokens;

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
/// fixed values in snapshots and tests). Only the light/dark app mode is
/// followed: both themes use their own fixed accent (Faz 18), so
/// `COLOR_HIGHLIGHT` no longer changes any colour.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct SystemTheme {
    pub apps_light: bool,
}

impl Default for SystemTheme {
    fn default() -> SystemTheme {
        SystemTheme { apps_light: true }
    }
}

impl SystemTheme {
    pub fn read() -> SystemTheme {
        SystemTheme {
            apps_light: crate::sys::registry::apps_use_light_theme(),
        }
    }
}

/// Resolves the effective tokens: the theme's own, with the colour scheme of
/// Preferences › Colors and Fonts on top (Faz 42, `appearance::set_colors`;
/// none by default).
pub fn resolve(mode: ThemeMode, sys: SystemTheme) -> Tokens {
    let dark = match mode {
        ThemeMode::System => !sys.apps_light,
        ThemeMode::Light => false,
        ThemeMode::Dark => true,
    };
    let mut t = if dark {
        Tokens::dark()
    } else {
        Tokens::light()
    };
    super::appearance::apply(&mut t, &super::appearance::colors(dark));
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution() {
        let sys = SystemTheme { apps_light: false };
        assert!(resolve(ThemeMode::System, sys).dark);
        assert!(!resolve(ThemeMode::Light, sys).dark);
        assert!(resolve(ThemeMode::Dark, SystemTheme::default()).dark);
        // The light accent is fixed: Windows' accent colour is not followed.
        let light = resolve(ThemeMode::System, SystemTheme::default());
        assert!(!light.dark);
        assert_eq!(light.accent, super::super::tokens::LIGHT_ACCENT);
        assert_eq!(ThemeMode::parse("Dark"), Some(ThemeMode::Dark));
    }
}

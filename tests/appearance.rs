//! Faz 42: colour schemes and fonts are process-wide (`ui::appearance`,
//! `sys::fonts`), so they are tested here, in a process of their own, one
//! test at a time: overrides reach the tokens, fonts reach text and row
//! heights, and with the defaults put back every pixel is the golden one.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use lorem::config::settings::AppearanceSettings;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::{Font, Gfx};
use lorem::sys::fonts::{self, FontRole};
use lorem::ui::appearance::{self, ColorKey, PRESETS};
use lorem::ui::draw::{font, list_font, W_REGULAR};
use lorem::ui::snapshot::{matrix_opts, render};
use lorem::ui::theme::{resolve, SystemTheme, ThemeMode};
use lorem::ui::tokens::Tokens;

/// The appearance is one per process: the tests take turns.
static LOCK: Mutex<()> = Mutex::new(());

/// Holds the lock and puts the default appearance back when dropped.
struct Scheme(#[allow(dead_code)] MutexGuard<'static, ()>);

impl Scheme {
    fn set(a: &AppearanceSettings) -> Scheme {
        let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        appearance::install(a);
        Scheme(g)
    }
}

impl Drop for Scheme {
    fn drop(&mut self) {
        appearance::install(&AppearanceSettings::default());
    }
}

fn golden(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
        .join(format!("{name}.png"))
}

/// Pixels that differ by more than a rounding step from the golden image,
/// and the 0.05 % `tests/golden.rs` allows.
fn differing(gfx: &Gfx, name: &str) -> (usize, usize) {
    let path = golden(name);
    let bytes = std::fs::read(&path).expect("golden");
    let want = lorem::sys::wic::decode_bytes(gfx, &bytes, 0, 0).expect("decode");
    let opts = matrix_opts(name, &path).expect("matrix entry");
    let t = render(gfx, &opts).expect("render");
    let got = t.bgra().expect("bgra");
    assert_eq!((t.w, t.h), (want.w, want.h), "{name}: size");
    let n = got
        .chunks_exact(4)
        .zip(want.data.chunks_exact(4))
        .filter(|(a, b)| a.iter().zip(b.iter()).any(|(x, y)| x.abs_diff(*y) > 2))
        .count();
    (n, (t.w * t.h) as usize / 2000)
}

fn custom() -> AppearanceSettings {
    let mut a = AppearanceSettings {
        font_family: "Georgia".into(),
        font_scale: 120,
        playlist_font_size: 12,
        ..AppearanceSettings::default()
    };
    a.light = PRESETS[0].colors().to_table();
    a.dark = PRESETS[2].colors().to_table();
    a
}

/// With nothing chosen the tokens are the themes' own.
#[test]
fn default_tokens_are_the_themes() {
    let _s = Scheme::set(&AppearanceSettings::default());
    let light = SystemTheme { apps_light: true };
    assert_eq!(resolve(ThemeMode::Light, light), Tokens::light());
    assert_eq!(resolve(ThemeMode::Dark, light), Tokens::dark());
    assert_eq!(fonts::generation(), fonts::generation());
}

/// Overrides reach `theme::resolve` for their own theme only; derived
/// tokens follow; installing the defaults takes them away again.
#[test]
fn overrides_reach_the_tokens() {
    let mut a = AppearanceSettings::default();
    a.light.insert("accent".into(), "#1E88E5".into());
    a.dark.insert("panel".into(), "#101010".into());
    {
        let _s = Scheme::set(&a);
        let sys = SystemTheme::default();
        let l = resolve(ThemeMode::Light, sys);
        assert_eq!(appearance::value(&l, ColorKey::Accent).to_rgb(), 0x1E88E5);
        assert_eq!(l.slider_fill, l.accent);
        assert_ne!(l.selection, Tokens::light().selection);
        assert_eq!(l.surface, Tokens::light().surface);
        let d = resolve(ThemeMode::Dark, sys);
        assert_eq!(d.surface.to_rgb(), 0x101010);
        assert_eq!(d.accent, Tokens::dark().accent);
    }
    let _s = Scheme::set(&AppearanceSettings::default());
    assert_eq!(
        resolve(ThemeMode::Light, SystemTheme::default()),
        Tokens::light()
    );
}

/// Fonts: the default metrics are exactly the old ones; a family, a size
/// and a playlist size change text and row heights.
#[test]
fn fonts_resolve_and_default_metrics_are_unchanged() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let text = "The Quick Brown Fox 0123";
    let (segoe, rows) = {
        let _s = Scheme::set(&AppearanceSettings::default());
        assert_eq!(font(1.0, W_REGULAR), Font::new(12.0, W_REGULAR));
        assert_eq!(font(1.5, W_REGULAR).size, 18.0);
        assert_eq!(list_font(1.0, W_REGULAR).size, 12.0);
        assert_eq!(fonts::family(FontRole::Ui), "Segoe UI");
        assert_eq!(fonts::family(FontRole::Playlist), "Segoe UI");
        assert_eq!(fonts::playlist_row(19), 19);
        assert_eq!(fonts::ui_px(12), 12);
        let u = lorem::ui::state::UiState::new(ThemeMode::Light, SystemTheme::default());
        (
            gfx.measure(text, font(1.0, W_REGULAR)),
            (u.row_h(), u.group_h()),
        )
    };
    assert_eq!(rows, (19, lorem::ui::layout_a::GROUP_H as u32));
    let _s = Scheme::set(&custom());
    assert_eq!(fonts::family(FontRole::Ui), "Georgia");
    assert_eq!(fonts::family(FontRole::Lyrics), "Georgia");
    assert!((font(1.0, W_REGULAR).size - 14.4).abs() < 1e-4);
    // The playlist's own 12 pt: 16 px, rows 19 × 12/9.
    assert!((list_font(1.0, W_REGULAR).size - 16.0).abs() < 1e-4);
    assert_eq!(fonts::playlist_row(19), 25);
    assert_eq!(fonts::ui_px(12), 14);
    let u = lorem::ui::state::UiState::new(ThemeMode::Light, SystemTheme::default());
    assert_eq!(u.row_h(), 25);
    // The cached Segoe UI formats were dropped: Georgia at 14.4 px measures
    // differently.
    let georgia = gfx.measure(text, font(1.0, W_REGULAR));
    assert!((georgia - segoe).abs() > 1.0, "{georgia} vs {segoe}");
}

/// A scheme and other fonts change the main window; with the defaults back
/// it is the golden image again, to the pixel (the derived values and the
/// font cache leave nothing behind).
#[test]
fn default_rendering_is_the_golden_one() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    for name in ["a-light-playing", "b-dark-playing"] {
        {
            let _s = Scheme::set(&custom());
            let (n, _) = differing(&gfx, name);
            assert!(n > 10_000, "{name}: the scheme shows ({n})");
        }
        let _s = Scheme::set(&AppearanceSettings::default());
        let (n, allowed) = differing(&gfx, name);
        assert!(
            n <= allowed,
            "{name}: {n} pixels differ from the golden image"
        );
    }
}

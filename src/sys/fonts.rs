//! Process-wide font choices (Faz 42): the families of the interface, the
//! playlist rows, the lyrics and the format-string editors, the interface font
//! size and the playlist font size.
//!
//! They are read where text is created — `Gfx::format` (DirectWrite text
//! formats, whose cache follows [`generation`]), native EDITs and
//! `ui::draw::font` — so no call site passes them on. With nothing chosen
//! every value is the built-in one (Segoe UI at 100 %) and text is created
//! exactly as before: `ui_scale()` is exactly 1.0 and the playlist rows keep
//! their heights.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::RwLock;

use windows::Win32::Foundation::BOOL;
use windows::Win32::Graphics::DirectWrite::IDWriteFontCollection;

use super::d2d::Gfx;

/// The interface font when none is chosen (§7.2).
pub const DEFAULT_FAMILY: &str = "Segoe UI";
/// Interface font size range, percent of 9 pt.
pub const SCALE_RANGE: (u32, u32) = (90, 130);
/// Playlist font size range, points (0 = the interface size).
pub const PLAYLIST_PT_RANGE: (u32, u32) = (7, 16);
/// The interface font size in points at 100 % (§7.2: 9 pt = 12 px).
pub const BASE_PT: u32 = 9;

/// What a piece of text is: each role may have its own family.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum FontRole {
    /// Everything not listed below.
    #[default]
    Ui,
    /// Playlist rows and group headers.
    Playlist,
    /// The lyrics panel and window.
    Lyrics,
    /// The text boxes of format strings (Display › Formatting, grouping).
    Mono,
}

/// The chosen fonts; empty families and zero sizes follow the defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontChoice {
    /// Interface family (empty: Segoe UI).
    pub ui: String,
    /// Interface size in percent (0 or 100: 100 %), within [`SCALE_RANGE`].
    pub scale_pct: u32,
    /// Playlist family (empty: the interface family).
    pub playlist: String,
    /// Playlist size in points (0: the interface size).
    pub playlist_pt: u32,
    /// Lyrics family (empty: the interface family).
    pub lyrics: String,
    /// Format-string editors' family (empty: the interface family).
    pub mono: String,
}

impl FontChoice {
    /// The interface size as a factor (exactly 1.0 at 100 %).
    pub fn ui_scale(&self) -> f32 {
        scale_of(self.scale_pct)
    }

    /// Playlist text size relative to 12 px (exactly 1.0 by default).
    pub fn playlist_factor(&self) -> f32 {
        playlist_factor_of(self.scale_pct, self.playlist_pt)
    }

    /// The family used for `role`.
    pub fn family(&self, role: FontRole) -> &str {
        let ui = if self.ui.trim().is_empty() {
            DEFAULT_FAMILY
        } else {
            self.ui.trim()
        };
        let own = match role {
            FontRole::Ui => "",
            FontRole::Playlist => self.playlist.trim(),
            FontRole::Lyrics => self.lyrics.trim(),
            FontRole::Mono => self.mono.trim(),
        };
        if own.is_empty() {
            ui
        } else {
            own
        }
    }
}

fn scale_of(pct: u32) -> f32 {
    if pct == 0 || pct == 100 {
        1.0
    } else {
        pct.clamp(SCALE_RANGE.0, SCALE_RANGE.1) as f32 / 100.0
    }
}

fn playlist_factor_of(scale_pct: u32, pt: u32) -> f32 {
    if pt == 0 {
        scale_of(scale_pct)
    } else if pt == BASE_PT {
        1.0
    } else {
        pt.clamp(PLAYLIST_PT_RANGE.0, PLAYLIST_PT_RANGE.1) as f32 / BASE_PT as f32
    }
}

static CHOICE: RwLock<Option<FontChoice>> = RwLock::new(None);
/// Bumped on every change: text format caches compare it.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// `scale_pct` and `playlist_pt` of [`CHOICE`], read on every `ui::draw::font`.
static SCALE_PCT: AtomicU32 = AtomicU32::new(0);
static PLAYLIST_PT: AtomicU32 = AtomicU32::new(0);

/// Sets the fonts for the whole process; text created afterwards uses them.
pub fn set(choice: FontChoice) {
    let next = (choice != FontChoice::default()).then_some(choice);
    let mut cur = CHOICE.write().unwrap_or_else(|e| e.into_inner());
    if *cur == next {
        return;
    }
    let (pct, pt) = next
        .as_ref()
        .map_or((0, 0), |c| (c.scale_pct, c.playlist_pt));
    SCALE_PCT.store(pct, Ordering::Release);
    PLAYLIST_PT.store(pt, Ordering::Release);
    *cur = next;
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// The fonts in use.
pub fn current() -> FontChoice {
    CHOICE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

/// Changes with every [`set`] that changed something.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// The family of `role` in use.
pub fn family(role: FontRole) -> String {
    let cur = CHOICE.read().unwrap_or_else(|e| e.into_inner());
    match cur.as_ref() {
        Some(c) => c.family(role).to_owned(),
        None => DEFAULT_FAMILY.to_owned(),
    }
}

/// The interface font size factor in use (exactly 1.0 at 100 %).
pub fn ui_scale() -> f32 {
    scale_of(SCALE_PCT.load(Ordering::Acquire))
}

/// The playlist font size relative to 12 px (exactly 1.0 by default).
pub fn playlist_factor() -> f32 {
    playlist_factor_of(
        SCALE_PCT.load(Ordering::Acquire),
        PLAYLIST_PT.load(Ordering::Acquire),
    )
}

/// A row height (96 DPI) for playlist text of [`playlist_factor`]: the same
/// value by default.
pub fn playlist_row(h: u32) -> u32 {
    let f = playlist_factor();
    if f == 1.0 {
        h
    } else {
        (h as f32 * f).round() as u32
    }
}

/// `px` for the interface size in use (unchanged at 100 %).
pub fn ui_px(px: i32) -> i32 {
    let f = ui_scale();
    if f == 1.0 {
        px
    } else {
        (px as f32 * f).round() as i32
    }
}

/// The font families installed (DirectWrite's system collection), in their
/// English (or first) names, sorted without case; vertical (`@`) families
/// are left out.
pub fn system_families(gfx: &Gfx) -> Vec<String> {
    let mut out = Vec::new();
    let mut coll: Option<IDWriteFontCollection> = None;
    // SAFETY: plain DirectWrite calls; every buffer is sized from the length
    // DirectWrite reports (plus the terminating NUL).
    unsafe {
        if gfx
            .dwrite
            .GetSystemFontCollection(&mut coll, BOOL(0))
            .is_err()
        {
            return out;
        }
        let Some(coll) = coll else {
            return out;
        };
        for i in 0..coll.GetFontFamilyCount() {
            let Ok(fam) = coll.GetFontFamily(i) else {
                continue;
            };
            let Ok(names) = fam.GetFamilyNames() else {
                continue;
            };
            let mut index = 0u32;
            let mut exists = BOOL(0);
            let en = super::wide("en-us");
            if names
                .FindLocaleName(windows::core::PCWSTR(en.as_ptr()), &mut index, &mut exists)
                .is_err()
                || !exists.as_bool()
            {
                index = 0;
            }
            if names.GetCount() == 0 {
                continue;
            }
            let Ok(len) = names.GetStringLength(index) else {
                continue;
            };
            let mut buf = vec![0u16; len as usize + 1];
            if names.GetString(index, &mut buf).is_err() {
                continue;
            }
            let name = super::from_wide(&buf);
            if !name.is_empty() && !name.starts_with('@') {
                out.push(name);
            }
        }
    }
    out.sort_by_key(|s| s.to_lowercase());
    out.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing chosen: Segoe UI everywhere at exactly 100 %, rows unchanged.
    #[test]
    fn defaults_change_nothing() {
        let c = FontChoice::default();
        assert_eq!(c.ui_scale(), 1.0);
        assert_eq!(c.playlist_factor(), 1.0);
        for role in [
            FontRole::Ui,
            FontRole::Playlist,
            FontRole::Lyrics,
            FontRole::Mono,
        ] {
            assert_eq!(c.family(role), DEFAULT_FAMILY);
        }
        // 9 pt is the interface size: also exactly 1.0.
        assert_eq!(playlist_factor_of(0, BASE_PT), 1.0);
        assert_eq!(scale_of(100), 1.0);
    }

    /// The roles fall back to the interface family; sizes are clamped.
    #[test]
    fn families_and_sizes_resolve() {
        let c = FontChoice {
            ui: "Calibri".into(),
            scale_pct: 120,
            playlist: String::new(),
            playlist_pt: 0,
            lyrics: "Georgia".into(),
            mono: " Consolas ".into(),
        };
        assert_eq!(c.family(FontRole::Ui), "Calibri");
        assert_eq!(c.family(FontRole::Playlist), "Calibri");
        assert_eq!(c.family(FontRole::Lyrics), "Georgia");
        assert_eq!(c.family(FontRole::Mono), "Consolas");
        assert!((c.ui_scale() - 1.2).abs() < 1e-6);
        // The playlist follows the interface size unless it has its own.
        assert!((c.playlist_factor() - 1.2).abs() < 1e-6);
        let own = FontChoice {
            playlist_pt: 12,
            ..c.clone()
        };
        assert!((own.playlist_factor() - 12.0 / 9.0).abs() < 1e-6);
        assert_eq!(scale_of(500), 1.3);
        assert_eq!(scale_of(10), 0.9);
        assert_eq!(playlist_factor_of(100, 99), 16.0 / 9.0);
    }
}

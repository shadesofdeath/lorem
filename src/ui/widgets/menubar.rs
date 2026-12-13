//! Menu bar (§7.3: 20 px, item padding 0 7, 1 px border on hover/press, left gap 2).

use crate::geom::{px, Rect};
use crate::i18n::Lang;
use crate::ui::draw::Ctx;
use crate::ui::layout::m;
use std::sync::OnceLock;

/// Top-level menus of the interface language (§18): label and the UTF-16
/// index of the mnemonic character, e.g. `("File", 0)`, `("Düzen", 2)`.
pub static MENUS: Titles = Titles;

/// The texts of the top-level menus (`[menu.*] title`), in `MENUS` order.
const KEYS: [&str; 6] = [
    "menu.file.title",
    "menu.edit.title",
    "menu.view.title",
    "menu.playback.title",
    "menu.library.title",
    "menu.help.title",
];

/// English names of the top-level menus (`--menu menubar:Name` in snapshot
/// mode names them in English whatever the language).
pub const IDS: [&str; 6] = ["File", "Edit", "View", "Playback", "Library", "Help"];

/// [`MENUS`]: dereferences to the titles of the current interface language.
pub struct Titles;

impl std::ops::Deref for Titles {
    type Target = [(&'static str, u32); 6];

    fn deref(&self) -> &Self::Target {
        titles(crate::i18n::lang())
    }
}

/// The top-level menus in `lang`: the `&` marker becomes the mnemonic index.
pub fn titles(lang: Lang) -> &'static [(&'static str, u32); 6] {
    static OWNED: [OnceLock<[(String, u32); 6]>; 2] = [OnceLock::new(), OnceLock::new()];
    static TITLES: [OnceLock<[(&'static str, u32); 6]>; 2] = [OnceLock::new(), OnceLock::new()];
    let i = match lang {
        Lang::En => 0,
        Lang::Tr => 1,
    };
    TITLES[i].get_or_init(|| {
        let owned = OWNED[i].get_or_init(|| {
            KEYS.map(|k| {
                let (text, mn, _) = crate::ui::menu::parse_label(crate::i18n::text_in(lang, k));
                (text, mn.unwrap_or(0))
            })
        });
        std::array::from_fn(|j| (owned[j].0.as_str(), owned[j].1))
    })
}

/// The top-level menu named `name`: its English name ([`IDS`]) or its title
/// in the current language, ignoring case.
pub fn index(name: &str) -> Option<usize> {
    let name = name.trim();
    IDS.iter()
        .position(|id| id.eq_ignore_ascii_case(name))
        .or_else(|| {
            let lower = crate::i18n::to_lower(name);
            MENUS
                .iter()
                .position(|(l, _)| crate::i18n::to_lower(l) == lower)
        })
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ItemState {
    Normal,
    Hover,
    Open,
}

/// Item rectangles; `measure` returns the text width in pixels.
pub fn item_rects(
    bar: Rect,
    scale: f32,
    labels: &[&str],
    measure: &dyn Fn(&str) -> f32,
) -> Vec<Rect> {
    let pad = px(m::MENU_ITEM_PAD_X, scale);
    let mut x = bar.x + px(m::MENUBAR_LEFT, scale);
    labels
        .iter()
        .map(|l| {
            let w = measure(l).ceil() as i32 + 2 * pad;
            let r = Rect::new(x, bar.y, w, bar.h);
            x += w;
            r
        })
        .collect()
}

pub fn draw(
    cx: &Ctx,
    bar: Rect,
    items: &[Rect],
    labels: &[(String, u32)],
    state: &dyn Fn(usize) -> ItemState,
    mnemonics: bool,
) {
    let t = cx.t;
    cx.c.fill(bar, t.menubar_bg);
    for (i, (r, (label, mn))) in items.iter().zip(labels.iter()).enumerate() {
        match state(i) {
            ItemState::Normal => {}
            ItemState::Hover => {
                cx.c.fill(*r, t.hover_chrome);
                cx.c.frame(*r, t.hover_chrome_border, 1);
            }
            ItemState::Open => {
                cx.c.fill(*r, t.pressed);
                cx.c.frame(*r, t.pressed_border, 1);
            }
        }
        let style = cx
            .style(t.text)
            .align(crate::sys::d2d::Align::Center)
            .underline(if mnemonics { Some(*mn) } else { None });
        cx.c.text(label, *r, &style);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_follow_the_language() {
        assert_eq!(
            *titles(Lang::En),
            [
                ("File", 0),
                ("Edit", 0),
                ("View", 0),
                ("Playback", 0),
                ("Library", 0),
                ("Help", 0),
            ]
        );
        assert_eq!(
            *titles(Lang::Tr),
            [
                ("Dosya", 0),
                ("Düzen", 2),
                ("Görünüm", 0),
                ("Çalma", 0),
                ("Kitaplık", 0),
                ("Yardım", 0),
            ]
        );
        // The English names always find their menu.
        assert_eq!(index("File"), Some(0));
        assert_eq!(index(" help "), Some(5));
        assert_eq!(index("Nothing"), None);
    }
}

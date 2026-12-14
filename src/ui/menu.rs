//! Popup menus (§7.3 "Açılır menü"): model, layout, painting, hit testing and
//! keyboard navigation. Used by the menu bar, context menus and combos.

use crate::app::commands::Cmd;
use crate::app::model::Order;
use crate::geom::{px, Rect};
use crate::sys::d2d::{Align, Shape};
use crate::ui::draw::{Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::icons;
use crate::ui::menu_icons as mi;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum Check {
    #[default]
    None,
    Checked,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Cmd(Cmd),
    Submenu(Menu),
    Separator,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub action: Action,
    /// Label; `&` marks the mnemonic (`&&` = literal ampersand).
    pub label: String,
    pub shortcut: String,
    pub enabled: bool,
    pub check: Check,
    /// Default item (Semibold).
    pub default: bool,
    /// Icon in the check column (Faz 49), framed while the item is checked;
    /// [`Item::cmd`] takes its command's ([`cmd_icon`]).
    pub icon: Option<&'static [Shape]>,
}

impl Item {
    pub fn cmd(label: &str, cmd: Cmd) -> Item {
        Item {
            action: Action::Cmd(cmd),
            label: label.to_string(),
            shortcut: String::new(),
            enabled: true,
            check: Check::None,
            default: false,
            icon: cmd_icon(cmd),
        }
    }

    pub fn sub(label: &str, menu: Menu) -> Item {
        Item {
            action: Action::Submenu(menu),
            label: label.to_string(),
            shortcut: String::new(),
            enabled: true,
            check: Check::None,
            default: false,
            icon: None,
        }
    }

    pub fn sep() -> Item {
        Item {
            action: Action::Separator,
            label: String::new(),
            shortcut: String::new(),
            enabled: true,
            check: Check::None,
            default: false,
            icon: None,
        }
    }

    pub fn key(mut self, s: impl Into<String>) -> Item {
        self.shortcut = s.into();
        self
    }

    pub fn enabled(mut self, on: bool) -> Item {
        self.enabled = on;
        self
    }

    pub fn checked(mut self, on: bool) -> Item {
        self.check = if on { Check::Checked } else { Check::None };
        self
    }

    pub fn bold(mut self) -> Item {
        self.default = true;
        self
    }

    /// Shows `icon` (submenus, or another icon than the command's).
    pub fn icon(mut self, icon: &'static [Shape]) -> Item {
        self.icon = Some(icon);
        self
    }

    /// Shows `icon`, or none.
    pub fn icon_opt(mut self, icon: Option<&'static [Shape]>) -> Item {
        self.icon = icon;
        self
    }

    pub fn is_separator(&self) -> bool {
        matches!(self.action, Action::Separator)
    }

    /// Selectable by keyboard / mouse.
    pub fn is_active(&self) -> bool {
        self.enabled && !self.is_separator()
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Menu {
    pub items: Vec<Item>,
}

impl Menu {
    pub fn new(items: Vec<Item>) -> Menu {
        Menu { items }
    }
}

/// `c` in lower case, for comparing mnemonics: with the Turkish rules in a
/// Turkish interface (`I` → `ı`, `İ` → `i`; §18).
fn fold(c: char) -> Option<char> {
    crate::i18n::to_lower(c.encode_utf8(&mut [0; 4]))
        .chars()
        .next()
}

/// Label without `&` markers, the UTF-16 index of the mnemonic character and
/// that character in lower case.
pub fn parse_label(label: &str) -> (String, Option<u32>, Option<char>) {
    let mut out = String::with_capacity(label.len());
    let mut mn_index = None;
    let mut mn_char = None;
    let mut chars = label.chars().peekable();
    let mut utf16 = 0u32;
    while let Some(c) = chars.next() {
        if c == '&' {
            match chars.peek() {
                Some('&') => {
                    chars.next();
                    out.push('&');
                    utf16 += 1;
                }
                Some(&n) if mn_index.is_none() => {
                    mn_index = Some(utf16);
                    mn_char = fold(n);
                }
                _ => {}
            }
            continue;
        }
        out.push(c);
        utf16 += c.len_utf16() as u32;
    }
    (out, mn_index, mn_char)
}

/// Geometry of one open menu, in the coordinate space it is drawn in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuLayout {
    /// Outer rectangle including the 1 px border.
    pub rect: Rect,
    pub items: Vec<Rect>,
}

pub struct Metrics {
    pub item_h: i32,
    pub sep_h: i32,
    pub pad: i32,
    pub text_x: i32,
    pub min_w: i32,
}

pub fn metrics(scale: f32) -> Metrics {
    Metrics {
        item_h: px(22, scale),
        sep_h: px(3, scale) * 2 + 1,
        pad: px(2, scale),
        text_x: px(28, scale),
        min_w: px(200, scale),
    }
}

/// Width/height of a menu; `measure(text, weight)` → pixels.
pub fn measure_menu(menu: &Menu, scale: f32, measure: &dyn Fn(&str, u16) -> f32) -> (i32, i32) {
    let m = metrics(scale);
    let mut label_w = 0i32;
    let mut key_w = 0i32;
    let mut has_sub = false;
    let mut h = 0;
    for it in &menu.items {
        if it.is_separator() {
            h += m.sep_h;
            continue;
        }
        h += m.item_h;
        let (text, _, _) = parse_label(&it.label);
        let w = if it.default { W_SEMIBOLD } else { W_REGULAR };
        label_w = label_w.max(measure(&text, w).ceil() as i32);
        if !it.shortcut.is_empty() {
            key_w = key_w.max(measure(&it.shortcut, W_REGULAR).ceil() as i32);
        }
        if matches!(it.action, Action::Submenu(_)) {
            has_sub = true;
        }
    }
    let gap = if key_w > 0 { px(24, scale) } else { 0 };
    let right = if has_sub {
        px(16 + 4, scale).max(px(12, scale))
    } else {
        px(12, scale)
    };
    let inner = m.text_x + label_w + gap + key_w + right;
    let w = (inner + 2 * m.pad + 2).max(m.min_w);
    (w, h + 2 * m.pad + 2)
}

/// Lays the menu out with its top-left corner at `origin`.
pub fn layout_at(menu: &Menu, origin: (i32, i32), size: (i32, i32), scale: f32) -> MenuLayout {
    let m = metrics(scale);
    let rect = Rect::new(origin.0, origin.1, size.0, size.1);
    let mut y = rect.y + 1 + m.pad;
    let x = rect.x + 1 + m.pad;
    let w = rect.w - 2 - 2 * m.pad;
    let items = menu
        .items
        .iter()
        .map(|it| {
            let h = if it.is_separator() { m.sep_h } else { m.item_h };
            let r = Rect::new(x, y, w, h);
            y += h;
            r
        })
        .collect();
    MenuLayout { rect, items }
}

/// Places a menu of `size` at the cursor (top-left at `at`), flipping left/up
/// when it would leave `bounds` (§7.3 "Menü yerleşimi").
pub fn place(at: (i32, i32), size: (i32, i32), bounds: Rect) -> (i32, i32) {
    let mut x = at.0;
    let mut y = at.1;
    if x + size.0 > bounds.right() {
        x = (at.0 - size.0).max(bounds.x);
    }
    if y + size.1 > bounds.bottom() {
        y = (at.1 - size.1).max(bounds.y);
    }
    (x, y)
}

/// Places a drop-down below `anchor` (menu bar item, combo), flipping above it.
pub fn place_below(anchor: Rect, size: (i32, i32), bounds: Rect) -> (i32, i32) {
    let mut x = anchor.x;
    let mut y = anchor.bottom();
    if x + size.0 > bounds.right() {
        x = (bounds.right() - size.0).max(bounds.x);
    }
    if y + size.1 > bounds.bottom() {
        y = (anchor.y - size.1).max(bounds.y);
    }
    (x, y)
}

/// Places a submenu next to its parent item, flipping to the left side.
pub fn place_submenu(
    parent: Rect,
    item: Rect,
    size: (i32, i32),
    bounds: Rect,
    scale: f32,
) -> (i32, i32) {
    let m = metrics(scale);
    let mut x = parent.right() - px(2, scale);
    let mut y = item.y - m.pad - 1;
    if x + size.0 > bounds.right() {
        x = (parent.x - size.0 + px(2, scale)).max(bounds.x);
    }
    if y + size.1 > bounds.bottom() {
        y = (bounds.bottom() - size.1).max(bounds.y);
    }
    (x, y)
}

pub fn hit(l: &MenuLayout, menu: &Menu, x: i32, y: i32) -> Option<usize> {
    if !l.rect.contains(x, y) {
        return None;
    }
    l.items
        .iter()
        .zip(menu.items.iter())
        .position(|(r, it)| r.contains(x, y) && !it.is_separator())
}

/// Next selectable item in direction `dir` (+1/−1), wrapping.
pub fn step(menu: &Menu, from: Option<usize>, dir: i32) -> Option<usize> {
    let n = menu.items.len() as i32;
    if n == 0 {
        return None;
    }
    let mut i = match from {
        Some(f) => f as i32,
        None => {
            if dir > 0 {
                -1
            } else {
                n
            }
        }
    };
    for _ in 0..n {
        i = (i + dir).rem_euclid(n);
        if menu.items.get(i as usize).is_some_and(|it| it.is_active()) {
            return Some(i as usize);
        }
    }
    None
}

/// Item whose mnemonic is `c` (lowercase).
pub fn mnemonic(menu: &Menu, c: char) -> Option<usize> {
    mnemonics(menu, c).first().copied()
}

/// Every active item whose mnemonic is `c`, in menu order.
pub fn mnemonics(menu: &Menu, c: char) -> Vec<usize> {
    let Some(c) = fold(c) else {
        return Vec::new();
    };
    menu.items
        .iter()
        .enumerate()
        .filter(|(_, it)| it.is_active() && parse_label(&it.label).2 == Some(c))
        .map(|(i, _)| i)
        .collect()
}

pub fn draw(cx: &Ctx, menu: &Menu, l: &MenuLayout, hot: Option<usize>, mnemonics: bool) {
    let t = cx.t;
    let m = metrics(cx.s);
    cx.c.fill(l.rect, t.menu_bg);
    cx.c.frame(l.rect, t.menu_border, 1);
    for (i, (it, r)) in menu.items.iter().zip(l.items.iter()).enumerate() {
        if it.is_separator() {
            // Margins 3 · 2 · 3 · 28 around the 1 px line (§7.3).
            let y = r.y + px(3, cx.s);
            let x0 = r.x + m.text_x;
            let x1 = r.right() - px(2, cx.s);
            cx.c.hline(x0, y, (x1 - x0).max(0), t.menu_separator);
            continue;
        }
        let is_hot = hot == Some(i) && it.enabled;
        if is_hot {
            // A rounded highlight inside the 2 px padding (Faz 18).
            cx.fill_round(*r, cx.radius(), t.menu_hover);
        }
        let text_c = if !it.enabled {
            t.text_disabled
        } else if is_hot {
            t.menu_hover_text
        } else {
            t.text
        };
        let gutter = Rect::new(r.x, r.y, m.text_x, r.h);
        match it.icon {
            Some(icon) => {
                if it.check == Check::Checked {
                    // Checked with an icon: the icon in a framed box (Faz 49).
                    let s = px(20, cx.s).min(r.h);
                    let b = Rect::new(
                        gutter.x + (gutter.w - s) / 2,
                        gutter.y + (gutter.h - s) / 2,
                        s,
                        s,
                    );
                    cx.round_box(b, cx.radius(), t.selection, t.accent);
                }
                cx.icon(icon, gutter, text_c);
            }
            None if it.check == Check::Checked => cx.icon(icons::CHECK, gutter, text_c),
            None => {}
        }
        let (text, mn, _) = parse_label(&it.label);
        let weight = if it.default { W_SEMIBOLD } else { W_REGULAR };
        let tx = r.x + m.text_x;
        let right_pad = px(12, cx.s);
        let text_r = Rect::new(tx, r.y, (r.right() - right_pad - tx).max(0), r.h);
        let style = cx
            .style_w(text_c, weight)
            .underline(if mnemonics { mn } else { None });
        cx.c.text(&text, text_r, &style);
        if !it.shortcut.is_empty() {
            let kc = if !it.enabled {
                t.text_disabled
            } else if is_hot {
                t.menu_accel_hover
            } else {
                t.menu_accel
            };
            let kr = Rect::new(tx, r.y, (r.right() - right_pad - tx).max(0), r.h);
            cx.c.text(&it.shortcut, kr, &cx.style(kc).align(Align::Right));
        }
        if matches!(it.action, Action::Submenu(_)) {
            let a = px(16, cx.s);
            let ax = r.right() - px(4, cx.s) - a;
            let ar = Rect::new(ax, r.y, a, r.h);
            cx.icon(icons::CHEVRON_RIGHT, ar, text_c);
        }
    }
}

/// The icon of a command's menu item (Faz 49); `None` for the items of value
/// lists (speeds, devices, durations, playlists, columns, presets…), which
/// keep the check mark.
pub fn cmd_icon(cmd: Cmd) -> Option<&'static [Shape]> {
    use crate::ui::vis::VisCmd;
    Some(match cmd {
        Cmd::Open => mi::FOLDER_OPEN,
        Cmd::AddFiles => mi::FILE_ADD,
        Cmd::AddFolder => mi::FOLDER_ADD,
        Cmd::AddLocation => mi::GLOBE,
        Cmd::NewPlaylist | Cmd::SendToNew => mi::LIST_ADD,
        Cmd::LoadPlaylist => mi::FILE_LIST,
        Cmd::SavePlaylist | Cmd::SavePlaylistAs | Cmd::LyricsSaveLrc | Cmd::SaveCover => mi::SAVE,
        Cmd::Backup => mi::EXPORT,
        Cmd::Restore => mi::IMPORT,
        Cmd::Preferences => mi::GEAR,
        Cmd::Exit => mi::EXIT,
        Cmd::Undo => mi::UNDO,
        Cmd::Redo => mi::REDO,
        Cmd::Cut => mi::CUT,
        Cmd::Copy | Cmd::LyricsCopy | Cmd::CopyCover | Cmd::DuplicatePlaylist => mi::COPY,
        Cmd::Paste => mi::PASTE,
        Cmd::SelectAll => mi::SELECT_ALL,
        Cmd::InvertSelection => mi::INVERT,
        Cmd::Remove | Cmd::DeleteCustomColumn(_) => mi::TRASH,
        Cmd::Crop => mi::CROP,
        Cmd::RemoveDead => mi::FILE_X,
        Cmd::RemoveDuplicates => mi::COPY_MINUS,
        Cmd::SortArtist => mi::PERSON,
        Cmd::SortAlbum => mi::DISC,
        Cmd::SortTitle => mi::TEXT,
        Cmd::SortTrackNumber | Cmd::AutoTrackNumber => mi::HASH,
        Cmd::SortPath => mi::FOLDER,
        Cmd::SortRandomize => mi::SHUFFLE,
        Cmd::SortReverse => mi::SWAP,
        Cmd::LayoutClassic => mi::LAYOUT_CLASSIC,
        Cmd::LayoutAdvanced => mi::LAYOUT_ADVANCED,
        Cmd::LayoutCustom => mi::LAYOUT_CUSTOM,
        Cmd::CustomizeLayout | Cmd::CustomizeToolbar => mi::SLIDERS,
        Cmd::ThemeSystem => mi::MONITOR,
        Cmd::ThemeLight => mi::SUN,
        Cmd::ThemeDark => mi::MOON,
        Cmd::Lyrics => mi::LYRICS,
        Cmd::MiniPlayer => mi::MINI_PLAYER,
        Cmd::ToolbarVisible => mi::TOOLBAR,
        Cmd::StatusBar => mi::STATUS_BAR,
        Cmd::WaveformSeekbar => mi::WAVEFORM,
        Cmd::AlbumGrid => mi::GRID,
        Cmd::PlaylistManager => mi::PLAYLISTS,
        Cmd::AlwaysOnTop => mi::PIN,
        Cmd::Play
        | Cmd::PlayFocused
        | Cmd::TreePlay
        | Cmd::FilterPlay
        | Cmd::GridPlay
        | Cmd::ManagerPlay => mi::PLAY,
        Cmd::Pause => mi::PAUSE,
        Cmd::PlayPause => mi::PLAY_PAUSE,
        Cmd::Stop => mi::STOP,
        Cmd::Previous => mi::PREVIOUS,
        Cmd::Next => mi::NEXT,
        Cmd::Random => mi::DICE,
        Cmd::SetOrder(o) => match o {
            Order::Default => mi::ARROW_RIGHT,
            Order::RepeatPlaylist => mi::REPEAT,
            Order::RepeatTrack => mi::REPEAT_ONE,
            Order::Shuffle => mi::SHUFFLE,
            Order::SmartShuffle => mi::SMART_SHUFFLE,
        },
        Cmd::StopAfterCurrent => mi::NOTE,
        Cmd::StopAfterAlbum => mi::DISC,
        Cmd::StopAfterQueue | Cmd::AddToQueue => mi::QUEUE,
        Cmd::StopOnError => mi::WARNING,
        Cmd::AbSetA => mi::AB_A,
        Cmd::AbSetB => mi::AB_B,
        Cmd::AbClear => mi::AB_CLEAR,
        Cmd::IntroScan => mi::INTRO_SCAN,
        Cmd::ImportTagStats => mi::IMPORT,
        Cmd::ExportTagStats | Cmd::ExportExternalTags => mi::EXPORT,
        Cmd::ClearExternalTags | Cmd::RgRemove => mi::ERASER,
        Cmd::NextChapter => mi::CHAPTER_NEXT,
        Cmd::PreviousChapter => mi::CHAPTER_PREV,
        Cmd::ArtistRadio | Cmd::ArtistRadioSelection => mi::BROADCAST,
        Cmd::CursorFollowsPlayback => mi::LOCATE,
        Cmd::Equalizer => mi::EQUALIZER,
        Cmd::ParametricEq => mi::PEQ,
        Cmd::Crossfeed => mi::HEADPHONES,
        Cmd::DspManager => mi::CHAIN,
        Cmd::Exclusive => mi::LOCK,
        Cmd::SeekBack => mi::REWIND,
        Cmd::SeekForward => mi::FAST_FORWARD,
        Cmd::LibrarySearch | Cmd::LyricsSearch => mi::SEARCH,
        Cmd::RadioBrowser => mi::RADIO,
        Cmd::Rescan | Cmd::LyricsReload => mi::REFRESH,
        Cmd::ConfigureFolders => mi::FOLDER_LIST,
        Cmd::HealthCenter => mi::HEALTH,
        Cmd::OrganizeLibrary | Cmd::Organize => mi::FOLDER_MOVE,
        Cmd::ListeningStats => mi::CHART,
        Cmd::PlayCd(_) => mi::DISC,
        Cmd::RipCd(_) => mi::DISC_RIP,
        Cmd::RgScanTracks => mi::NOTE,
        Cmd::RgScanAlbums => mi::DISC,
        Cmd::FormatFromFileName => mi::FILE_TEXT,
        Cmd::BulkTagEditor => mi::TAGS,
        // The "no presets yet" line has no command behind it.
        Cmd::QuickTag(u8::MAX) => return None,
        Cmd::QuickTag(_) | Cmd::TreeQuickTag(_) => mi::TAG,
        Cmd::EditQuickTags | Cmd::LyricsEdit | Cmd::EditCustomColumn(_) | Cmd::EditAutoplaylist => {
            mi::PENCIL
        }
        Cmd::AnalyzeBpmKey => mi::METRONOME,
        Cmd::LyricsEmbed | Cmd::EmbedCover => mi::IMPORT,
        Cmd::LyricsOffsetUp => mi::ARROW_UP,
        Cmd::LyricsOffsetDown => mi::ARROW_DOWN,
        Cmd::LyricsOffsetReset | Cmd::ResetColumns => mi::RESET,
        Cmd::LyricsAlign(0) => mi::ALIGN_LEFT,
        Cmd::LyricsAlign(_) => mi::ALIGN_CENTER,
        Cmd::Vis(VisCmd::SpectrumPeaks | VisCmd::MeterPeaks) => mi::PEAK,
        Cmd::CheckUpdates => mi::DOWNLOAD,
        Cmd::About => mi::INFO,
        Cmd::UpdatePage => mi::GLOBE,
        Cmd::ShowInExplorer | Cmd::GridShowInExplorer => mi::FOLDER,
        Cmd::TreeSendCurrent | Cmd::FilterSendCurrent => mi::SEND,
        Cmd::TreeAddCurrent | Cmd::FilterAddCurrent | Cmd::GridAddCurrent => mi::PLUS,
        Cmd::TreeSendNew | Cmd::FilterSendNew | Cmd::GridSendNew => mi::LIST_ADD,
        Cmd::Properties => mi::PROPERTIES,
        Cmd::Convert => mi::CONVERT,
        Cmd::RenamePlaylist => mi::RENAME,
        Cmd::ClosePlaylist => mi::CLOSE,
        Cmd::NewAutoplaylist => mi::WAND,
        Cmd::NewCustomColumn | Cmd::FilterAddList => mi::COLUMN_ADD,
        Cmd::FilterRemoveList => mi::COLUMN_REMOVE,
        Cmd::ShowWindow => mi::WINDOW,
        Cmd::CustomCommand(..) => mi::TERMINAL,
        _ => return None,
    })
}

impl MenuLayout {
    /// The same layout moved by (dx, dy) (client → popup-local coordinates).
    pub fn translated(&self, dx: i32, dy: i32) -> MenuLayout {
        MenuLayout {
            rect: self.rect.offset(dx, dy),
            items: self.items.iter().map(|r| r.offset(dx, dy)).collect(),
        }
    }
}

/// Text measurement used for menu sizing: (text, weight) → width in pixels.
pub type Measure<'a> = &'a dyn Fn(&str, u16) -> f32;

/// One open menu of a chain.
#[derive(Clone, Debug, PartialEq)]
pub struct Level {
    pub menu: Menu,
    pub layout: MenuLayout,
    pub hot: Option<usize>,
    /// Item of the previous level that opened this one.
    pub parent: Option<usize>,
}

/// Where the root menu appears.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Anchor {
    /// Top-left corner at the point (context menus).
    At(i32, i32),
    /// Below the rectangle (menu bar items, combos).
    Below(Rect),
}

/// Result of feeding input to a [`Stack`].
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    None,
    Redraw,
    /// (Re)start the submenu hover delay; call [`Stack::commit`] when it expires.
    Delay,
    Invoke(Cmd),
    Close,
    /// Left / Right at the root level (menu bar: switch to the neighbour menu).
    Prev,
    Next,
}

/// A chain of open popup menus (root + submenus) in one coordinate space.
#[derive(Clone, Debug, PartialEq)]
pub struct Stack {
    pub levels: Vec<Level>,
    pub bounds: Rect,
    pub scale: f32,
    /// Opened or driven by the keyboard: mnemonics underlined.
    pub keyboard: bool,
    /// Submenu change waiting for the hover delay: (level, hot item).
    pub pending: Option<(usize, Option<usize>)>,
}

impl Stack {
    pub fn open(menu: Menu, anchor: Anchor, bounds: Rect, scale: f32, measure: Measure) -> Stack {
        let size = measure_menu(&menu, scale, measure);
        let origin = match anchor {
            Anchor::At(x, y) => place((x, y), size, bounds),
            Anchor::Below(r) => place_below(r, size, bounds),
        };
        let layout = layout_at(&menu, origin, size, scale);
        Stack {
            levels: vec![Level {
                menu,
                layout,
                hot: None,
                parent: None,
            }],
            bounds,
            scale,
            keyboard: false,
            pending: None,
        }
    }

    /// Opened from the keyboard: first item hot, mnemonics shown.
    pub fn with_keyboard(mut self) -> Stack {
        self.keyboard = true;
        if let Some(l) = self.levels.first_mut() {
            l.hot = step(&l.menu, None, 1);
        }
        self
    }

    pub fn depth(&self) -> usize {
        self.levels.len()
    }

    /// (level, selectable item) under the point, deepest level first.
    pub fn hit(&self, x: i32, y: i32) -> Option<(usize, Option<usize>)> {
        self.levels
            .iter()
            .enumerate()
            .rev()
            .find(|(_, l)| l.layout.rect.contains(x, y))
            .map(|(i, l)| (i, hit(&l.layout, &l.menu, x, y)))
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.hit(x, y).is_some()
    }

    fn submenu_of(&self, level: usize, item: usize) -> Option<&Menu> {
        let it = self.levels.get(level)?.menu.items.get(item)?;
        match &it.action {
            Action::Submenu(m) if it.enabled => Some(m),
            _ => None,
        }
    }

    /// Is `item` of `level` the parent of the open level below it?
    fn is_open_parent(&self, level: usize, item: usize) -> bool {
        self.levels
            .get(level + 1)
            .is_some_and(|l| l.parent == Some(item))
    }

    /// Opens the submenu of `item` at `level` (closing anything deeper).
    pub fn open_sub(&mut self, level: usize, item: usize, measure: Measure) -> bool {
        let Some(menu) = self.submenu_of(level, item).cloned() else {
            return false;
        };
        if self.is_open_parent(level, item) {
            self.levels.truncate(level + 2);
            return true;
        }
        self.levels.truncate(level + 1);
        let Some(parent) = self.levels.get(level) else {
            return false;
        };
        let Some(item_r) = parent.layout.items.get(item).copied() else {
            return false;
        };
        let size = measure_menu(&menu, self.scale, measure);
        let origin = place_submenu(parent.layout.rect, item_r, size, self.bounds, self.scale);
        let layout = layout_at(&menu, origin, size, self.scale);
        let hot = if self.keyboard {
            step(&menu, None, 1)
        } else {
            None
        };
        if let Some(p) = self.levels.get_mut(level) {
            p.hot = Some(item);
        }
        self.levels.push(Level {
            menu,
            layout,
            hot,
            parent: Some(item),
        });
        true
    }

    /// Mouse moved to (x, y).
    pub fn mouse_move(&mut self, x: i32, y: i32) -> Outcome {
        let before: Vec<Option<usize>> = self.levels.iter().map(|l| l.hot).collect();
        let mut out = Outcome::None;
        match self.hit(x, y) {
            Some((l, Some(i))) => {
                self.keyboard = false;
                // Parents stay highlighted on the item that opened their child.
                for k in 0..l {
                    let parent = self.levels.get(k + 1).and_then(|c| c.parent);
                    if let Some(lv) = self.levels.get_mut(k) {
                        lv.hot = parent;
                    }
                }
                if let Some(lv) = self.levels.get_mut(l) {
                    lv.hot = Some(i);
                }
                let wants_change = if self.is_open_parent(l, i) {
                    // Back on the open parent: keep the child, cancel pending closes.
                    self.levels.len() > l + 2
                } else {
                    self.levels.len() > l + 1 || self.submenu_of(l, i).is_some()
                };
                if wants_change {
                    if self.pending != Some((l, Some(i))) {
                        self.pending = Some((l, Some(i)));
                        out = Outcome::Delay;
                    }
                } else if matches!(self.pending, Some((pl, _)) if pl >= l) {
                    self.pending = None;
                }
            }
            Some((l, None)) => {
                let keep = self
                    .levels
                    .get(l)
                    .and_then(|lv| lv.hot)
                    .is_some_and(|h| self.is_open_parent(l, h));
                if !keep {
                    if let Some(lv) = self.levels.get_mut(l) {
                        lv.hot = None;
                    }
                }
            }
            None => {
                if !self.keyboard {
                    let last = self.levels.len().saturating_sub(1);
                    if let Some(lv) = self.levels.get_mut(last) {
                        lv.hot = None;
                    }
                    if matches!(self.pending, Some((pl, _)) if pl == last) {
                        self.pending = None;
                    }
                }
            }
        }
        let after: Vec<Option<usize>> = self.levels.iter().map(|l| l.hot).collect();
        if out == Outcome::None && before != after {
            out = Outcome::Redraw;
        }
        out
    }

    /// Applies the pending hover change (the hover delay expired).
    pub fn commit(&mut self, measure: Measure) -> Outcome {
        let Some((l, item)) = self.pending.take() else {
            return Outcome::None;
        };
        if l >= self.levels.len() {
            return Outcome::None;
        }
        if self.levels.get(l).map(|lv| lv.hot) != Some(item) {
            return Outcome::None;
        }
        match item {
            Some(i) if self.submenu_of(l, i).is_some() => {
                self.open_sub(l, i, measure);
            }
            _ => self.levels.truncate(l + 1),
        }
        Outcome::Redraw
    }

    /// Mouse button pressed at (x, y): opens submenus at once.
    pub fn mouse_down(&mut self, x: i32, y: i32, measure: Measure) -> Outcome {
        match self.hit(x, y) {
            Some((l, Some(i))) => {
                if self.submenu_of(l, i).is_some() {
                    self.pending = None;
                    self.open_sub(l, i, measure);
                    Outcome::Redraw
                } else {
                    Outcome::None
                }
            }
            Some((_, None)) => Outcome::None,
            None => Outcome::Close,
        }
    }

    /// Mouse button released at (x, y): invokes command items.
    pub fn mouse_up(&mut self, x: i32, y: i32) -> Outcome {
        match self.hit(x, y) {
            Some((l, Some(i))) => match self.levels.get(l).and_then(|lv| lv.menu.items.get(i)) {
                Some(Item {
                    action: Action::Cmd(c),
                    enabled: true,
                    ..
                }) => Outcome::Invoke(*c),
                _ => Outcome::None,
            },
            _ => Outcome::None,
        }
    }

    fn activate(&mut self, l: usize, i: usize, measure: Measure) -> Outcome {
        let action = self
            .levels
            .get(l)
            .and_then(|lv| lv.menu.items.get(i))
            .filter(|it| it.enabled)
            .map(|it| it.action.clone());
        match action {
            Some(Action::Cmd(c)) => Outcome::Invoke(c),
            Some(Action::Submenu(_)) => {
                self.keyboard = true;
                self.open_sub(l, i, measure);
                Outcome::Redraw
            }
            _ => Outcome::None,
        }
    }

    /// Keyboard input (virtual key).
    pub fn key(&mut self, vk: u32, measure: Measure) -> Outcome {
        const ENTER: u32 = 0x0D;
        const ESC: u32 = 0x1B;
        const END: u32 = 0x23;
        const HOME: u32 = 0x24;
        const LEFT: u32 = 0x25;
        const UP: u32 = 0x26;
        const RIGHT: u32 = 0x27;
        const DOWN: u32 = 0x28;
        self.pending = None;
        let l = self.levels.len().saturating_sub(1);
        let Some(level) = self.levels.get(l) else {
            return Outcome::Close;
        };
        let hot = level.hot;
        match vk {
            DOWN | UP | HOME | END => {
                self.keyboard = true;
                let menu = &level.menu;
                let next = match vk {
                    DOWN => step(menu, hot, 1),
                    UP => step(menu, hot, -1),
                    HOME => step(menu, None, 1),
                    _ => step(menu, None, -1),
                };
                if let Some(lv) = self.levels.get_mut(l) {
                    lv.hot = next;
                }
                Outcome::Redraw
            }
            RIGHT => match hot {
                Some(i) if self.submenu_of(l, i).is_some() => {
                    self.keyboard = true;
                    self.open_sub(l, i, measure);
                    Outcome::Redraw
                }
                _ => Outcome::Next,
            },
            LEFT => {
                if l > 0 {
                    self.levels.truncate(l);
                    self.keyboard = true;
                    Outcome::Redraw
                } else {
                    Outcome::Prev
                }
            }
            ENTER => match hot {
                Some(i) => self.activate(l, i, measure),
                None => Outcome::None,
            },
            ESC => {
                if l > 0 {
                    self.levels.truncate(l);
                    Outcome::Redraw
                } else {
                    Outcome::Close
                }
            }
            _ => Outcome::None,
        }
    }

    /// Character typed: mnemonic of the deepest menu. A unique mnemonic activates its
    /// item; one shared by several items only moves the highlight to the next of them
    /// (Windows menus), Enter then activates it.
    pub fn char(&mut self, c: char, measure: Measure) -> Outcome {
        let l = self.levels.len().saturating_sub(1);
        let Some(lv) = self.levels.get_mut(l) else {
            return Outcome::None;
        };
        let matches = mnemonics(&lv.menu, c);
        let Some(&first) = matches.first() else {
            return Outcome::None;
        };
        self.keyboard = true;
        if matches.len() > 1 {
            let next = lv
                .hot
                .and_then(|h| matches.iter().copied().find(|&i| i > h))
                .unwrap_or(first);
            lv.hot = Some(next);
            return Outcome::Redraw;
        }
        lv.hot = Some(first);
        self.activate(l, first, measure)
    }

    /// Union of all level rectangles (for invalidation in snapshots).
    pub fn rects(&self) -> Vec<Rect> {
        self.levels.iter().map(|l| l.layout.rect).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu() -> Menu {
        Menu::new(vec![
            Item::cmd("&Open…", Cmd::Open).key("Ctrl+O"),
            Item::sep(),
            Item::cmd("&Disabled", Cmd::Exit).enabled(false),
            Item::cmd("E&xit", Cmd::Exit),
        ])
    }

    #[test]
    fn labels() {
        assert_eq!(parse_label("&Open"), ("Open".into(), Some(0), Some('o')));
        assert_eq!(parse_label("E&xit"), ("Exit".into(), Some(1), Some('x')));
        assert_eq!(parse_label("A && B"), ("A & B".into(), None, None));
    }

    #[test]
    fn stepping_skips_separators_and_disabled() {
        let m = menu();
        assert_eq!(step(&m, None, 1), Some(0));
        assert_eq!(step(&m, Some(0), 1), Some(3));
        assert_eq!(step(&m, Some(3), 1), Some(0));
        assert_eq!(step(&m, None, -1), Some(3));
        assert_eq!(mnemonic(&m, 'X'), Some(3));
        assert_eq!(mnemonic(&m, 'd'), None);
    }

    #[test]
    fn geometry() {
        let m = menu();
        let size = measure_menu(&m, 1.0, &|s, _| s.chars().count() as f32 * 6.0);
        assert_eq!(size.0, 200);
        // border 1 + pad 2, three items × 22 + separator 7.
        assert_eq!(size.1, 2 + 4 + 3 * 22 + 7);
        let l = layout_at(&m, (10, 20), size, 1.0);
        assert_eq!(l.items[0], Rect::new(13, 23, 194, 22));
        assert_eq!(l.items[1].h, 7);
        assert_eq!(hit(&l, &m, 50, 30), Some(0));
        assert_eq!(hit(&l, &m, 50, 47), None);
        let b = Rect::new(0, 0, 300, 200);
        assert_eq!(place((250, 150), size, b), (50, 150 - size.1));
        assert_eq!(place((5, 5), size, b), (5, 5));
    }

    fn nested() -> Menu {
        Menu::new(vec![
            Item::cmd("&Play", Cmd::Play),
            Item::sub(
                "&Order",
                Menu::new(vec![
                    Item::cmd("&Default", Cmd::SetOrder(crate::app::model::Order::Default)),
                    Item::cmd("&Shuffle", Cmd::SetOrder(crate::app::model::Order::Shuffle)),
                ]),
            ),
            Item::sep(),
            Item::cmd("E&xit", Cmd::Exit),
        ])
    }

    fn measure6(s: &str, _: u16) -> f32 {
        s.chars().count() as f32 * 6.0
    }

    #[test]
    fn stack_mouse_and_delay() {
        let bounds = Rect::new(0, 0, 1000, 800);
        let mut st = Stack::open(nested(), Anchor::At(100, 100), bounds, 1.0, &measure6);
        let order = st.levels[0].layout.items[1];
        // Hovering a submenu item asks for the delay, then commit opens it.
        assert_eq!(st.mouse_move(order.x + 5, order.y + 5), Outcome::Delay);
        assert_eq!(st.depth(), 1);
        assert_eq!(st.commit(&measure6), Outcome::Redraw);
        assert_eq!(st.depth(), 2);
        // The submenu sits to the right of the parent, aligned with the item.
        let sub = st.levels[1].layout.rect;
        assert_eq!(sub.x, st.levels[0].layout.rect.right() - 2);
        assert_eq!(sub.y, order.y - 3);
        // Moving into the submenu keeps the parent highlighted.
        let shuffle = st.levels[1].layout.items[1];
        assert_eq!(st.mouse_move(shuffle.x + 5, shuffle.y + 5), Outcome::Redraw);
        assert_eq!(st.levels[0].hot, Some(1));
        assert_eq!(
            st.mouse_up(shuffle.x + 5, shuffle.y + 5),
            Outcome::Invoke(Cmd::SetOrder(crate::app::model::Order::Shuffle))
        );
        // Hovering another parent item schedules the close of the submenu.
        let play = st.levels[0].layout.items[0];
        assert_eq!(st.mouse_move(play.x + 5, play.y + 5), Outcome::Delay);
        assert_eq!(st.depth(), 2);
        st.commit(&measure6);
        assert_eq!(st.depth(), 1);
        // Clicking outside closes.
        assert_eq!(st.mouse_down(5, 5, &measure6), Outcome::Close);
    }

    #[test]
    fn stack_keyboard() {
        let bounds = Rect::new(0, 0, 1000, 800);
        let mut st =
            Stack::open(nested(), Anchor::At(10, 10), bounds, 1.0, &measure6).with_keyboard();
        assert_eq!(st.levels[0].hot, Some(0));
        st.key(0x28, &measure6); // Down
        assert_eq!(st.levels[0].hot, Some(1));
        assert_eq!(st.key(0x27, &measure6), Outcome::Redraw); // Right opens
        assert_eq!(st.depth(), 2);
        assert_eq!(st.levels[1].hot, Some(0));
        assert_eq!(st.key(0x25, &measure6), Outcome::Redraw); // Left closes the submenu
        assert_eq!(st.depth(), 1);
        assert_eq!(st.key(0x25, &measure6), Outcome::Prev);
        st.key(0x26, &measure6); // Up wraps over the separator
        assert_eq!(st.levels[0].hot, Some(0));
        st.key(0x26, &measure6);
        assert_eq!(st.levels[0].hot, Some(3));
        assert_eq!(st.key(0x0D, &measure6), Outcome::Invoke(Cmd::Exit));
        assert_eq!(st.char('o', &measure6), Outcome::Redraw);
        assert_eq!(st.depth(), 2);
        assert_eq!(st.key(0x1B, &measure6), Outcome::Redraw);
        assert_eq!(st.key(0x1B, &measure6), Outcome::Close);
    }

    #[test]
    fn shared_mnemonics_cycle_without_activating() {
        let m = Menu::new(vec![
            Item::cmd("Pre&vious", Cmd::Previous),
            Item::cmd("&Next", Cmd::Next),
            Item::sep(),
            Item::cmd("Output de&vice", Cmd::OutputDefault),
            Item::cmd("&Video", Cmd::Exit).enabled(false),
        ]);
        assert_eq!(mnemonics(&m, 'V'), vec![0, 3]);
        let bounds = Rect::new(0, 0, 1000, 800);
        let mut st = Stack::open(m, Anchor::At(10, 10), bounds, 1.0, &measure6).with_keyboard();
        assert_eq!(st.char('v', &measure6), Outcome::Redraw);
        assert_eq!(st.levels[0].hot, Some(3));
        assert_eq!(st.char('v', &measure6), Outcome::Redraw);
        assert_eq!(st.levels[0].hot, Some(0));
        assert_eq!(st.key(0x0D, &measure6), Outcome::Invoke(Cmd::Previous));
        // A unique mnemonic still activates at once.
        assert_eq!(st.char('n', &measure6), Outcome::Invoke(Cmd::Next));
    }

    #[test]
    fn stack_flips_at_edges() {
        let bounds = Rect::new(0, 0, 400, 300);
        let st = Stack::open(nested(), Anchor::At(390, 290), bounds, 1.0, &measure6);
        let r = st.levels[0].layout.rect;
        assert!(r.right() <= 390 && r.bottom() <= 290);
        let below = Stack::open(
            nested(),
            Anchor::Below(Rect::new(50, 280, 40, 20)),
            bounds,
            1.0,
            &measure6,
        );
        assert_eq!(below.levels[0].layout.rect.bottom(), 280);
    }

    /// Faz 49: every menu icon stays inside the 16×16 design box, strokes
    /// included.
    #[test]
    fn menu_icons_fit_their_box() {
        use crate::sys::d2d::PathCmd;
        for (name, shapes) in mi::ALL {
            assert!(!shapes.is_empty(), "{name}");
            for s in shapes {
                let (pts, pad): (Vec<(f32, f32)>, f32) = match *s {
                    Shape::Line { cmds, stroke } | Shape::Path { cmds, stroke } => (
                        cmds.iter()
                            .flat_map(|c| match *c {
                                PathCmd::Move(x, y) | PathCmd::Line(x, y) => vec![(x, y)],
                                PathCmd::Cubic(ax, ay, bx, by, x, y) => {
                                    vec![(ax, ay), (bx, by), (x, y)]
                                }
                                PathCmd::Close => vec![],
                            })
                            .collect(),
                        stroke / 2.0,
                    ),
                    Shape::Circle { cx, cy, r, stroke } => {
                        (vec![(cx - r, cy - r), (cx + r, cy + r)], stroke / 2.0)
                    }
                    Shape::Rect { x, y, w, h } => (vec![(x, y), (x + w, y + h)], 0.0),
                    Shape::RectOutline { x, y, w, h, stroke } => {
                        (vec![(x, y), (x + w, y + h)], stroke / 2.0)
                    }
                };
                for (x, y) in pts {
                    let inside = |v: f32| v - pad >= -0.01 && v + pad <= 16.01;
                    assert!(inside(x) && inside(y), "{name}: ({x}, {y})");
                }
            }
        }
    }

    /// Faz 49: commands carry their icon, separators and submenus none until
    /// given one; value items (speeds, devices…) have none.
    #[test]
    fn items_take_their_commands_icon() {
        assert_eq!(Item::cmd("&Open…", Cmd::Open).icon, Some(mi::FOLDER_OPEN));
        assert_eq!(Item::cmd("1.25×", Cmd::Speed(125)).icon, None);
        assert_eq!(Item::cmd("Speakers", Cmd::OutputDevice(0)).icon, None);
        assert_eq!(Item::cmd("—", Cmd::QuickTag(u8::MAX)).icon, None);
        assert_eq!(Item::cmd("Calm", Cmd::QuickTag(0)).icon, Some(mi::TAG));
        assert_eq!(Item::sep().icon, None);
        let sub = Item::sub("&Order", Menu::default());
        assert_eq!(sub.icon, None);
        assert_eq!(sub.icon(mi::REPEAT).icon, Some(mi::REPEAT));
        assert_eq!(
            Item::cmd("&Play", Cmd::PlayPause).icon(mi::PAUSE).icon,
            Some(mi::PAUSE)
        );
    }
}

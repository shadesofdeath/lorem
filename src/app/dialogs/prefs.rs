//! Preferences window (§7.7: 720×520, min 640×480): page list on the left
//! (180 px, rows 20), the page on the right (padding 12, row spacing 6, Semibold
//! group titles), OK · Cancel · Apply at the bottom right. The twelve pages of
//! §17.2 in README order: the settings pages are declarative forms
//! ([`super::prefs_form`], rows in [`super::prefs_pages`]); Library manages the
//! library folders; Integrations (§16, [`super::prefs_integrations`]),
//! Keyboard Shortcuts (§17.2, [`super::prefs_shortcuts`]) and Plugins
//! (Faz 30, [`super::prefs_plugins`]) are components of their own; Display
//! has pages of its own for the format strings (Formatting, Faz 36) and the
//! colour scheme and fonts (Colors and Fonts, Faz 42, [`super::prefs_colors`]),
//! listed under it, and DSP one for VST3 plugins (Faz 38, [`super::prefs_vst3`]).
//! Click a page or press Ctrl+Tab to switch.
//!
//! The window keeps a working copy of [`PrefsValues`] and the copy last saved
//! or sent by the application ([`PrefsWindow::set_values`]); Apply is enabled
//! while they differ or the Library / Integrations / Keyboard Shortcuts pages
//! have changes. OK / Apply send `Action::SetWatch`, the Integrations page's
//! own save, then one `Action::PrefsSave` with the working copy, which has
//! taken over the Integrations values (so it never undoes them) and the
//! Keyboard Shortcuts page's `[shortcuts]`.
//!
//! Texts (§18) are read when the window lays out and paints; a language change
//! reaches it through [`PrefsWindow::retheme`] ([`PrefsWindow::relabel`]):
//! the title, the text boxes' cue banners and every label, then a new layout
//! of every page (label columns and buttons follow their texts).

use super::prefs_colors::{Change as ColorsChange, ColorsItem, ColorsPage};
use super::prefs_custom::{CustomItem, CustomizePage, Which2};
use super::prefs_form::{self as form, AppInfo, Effect, FormPage, FormPaint, Row, Target, Working};
use super::prefs_integrations::{self as integ, IntegrationsPage, Item};
use super::prefs_pages as pages;
use super::prefs_plugins::{self as plugins_page, PluginItem, PluginsPage};
use super::prefs_shortcuts::{KeyItem, ShortcutsPage};
use super::prefs_vst3::{Vst3Data, Vst3Item, Vst3Page};
use super::{Action, Buttons, DialogMenu, DialogWin, Env, PrefsCmd, PrefsValues};
use crate::app::commands::{Chord, Cmd};
use crate::geom::{px, Rect};
use crate::i18n::{self, Lang};
use crate::library::db::Folder;
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::mmdevice::DeviceInfo;
use crate::sys::window::{self, Event, Mods, MouseButton, WindowId};
use crate::t;
use crate::ui::draw::{font, Ctx, W_SEMIBOLD};
use crate::ui::formats::{FormatKind, Sample, SampleKey};
use crate::ui::menu::{Anchor, Outcome, Stack};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, CheckLook, BUTTON_H, CHECK_ROW};
use crate::util::text::format_thousands;

const PAD: i32 = 12;
const LIST_W: i32 = 180;
const ROW: i32 = 20;
const GAP: i32 = 6;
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
/// The Windows keys (not in `Mods`).
const VK_LWIN: u32 = 0x5B;
const VK_RWIN: u32 = 0x5C;

/// The pages in README order (§17.2), by their English names (the names
/// `--dialog preferences:<page>` takes; shown translated, [`page_title`]).
pub const PAGES: [&str; 19] = [
    "General",
    "Display",
    "Formatting",
    "Colors and Fonts",
    "Toolbar",
    "Menus",
    "Playback",
    "Output",
    "DSP",
    "VST3",
    "Library",
    "Tagging",
    "Lyrics",
    "Album Art",
    "Radio",
    "Integrations",
    "Keyboard Shortcuts",
    "Plugins",
    "Advanced",
];
/// Locale keys of the page names, in the order of [`PAGES`].
const PAGE_KEYS: [&str; 19] = [
    "prefs.page.general",
    "prefs.page.display",
    "format_strings.page",
    "prefs.page.colors",
    "prefs.page.toolbar",
    "prefs.page.menus",
    "prefs.page.playback",
    "prefs.page.output",
    "prefs.page.dsp",
    "prefs.page.vst3",
    "prefs.page.library",
    "prefs.page.tagging",
    "prefs.page.lyrics",
    "prefs.page.album_art",
    "prefs.page.radio",
    "prefs.page.integrations",
    "prefs.page.shortcuts",
    "prefs.page.plugins",
    "prefs.page.advanced",
];

/// The name of page `page` in the page list, in `lang`.
pub fn page_title(lang: Lang, page: usize) -> &'static str {
    PAGE_KEYS.get(page).map_or("", |k| i18n::text_in(lang, k))
}

pub const GENERAL: usize = 0;
pub const DISPLAY: usize = 1;
/// Display › Formatting (Faz 36): listed under Display, indented.
pub const FORMATTING: usize = 2;
/// Display › Colors and Fonts (Faz 42, `prefs_colors`), Display › Toolbar
/// and Display › Menus (Faz 41, `prefs_custom`): listed under Display,
/// indented.
pub const COLORS: usize = 3;
pub const TOOLBAR: usize = 4;
pub const MENUS: usize = 5;
pub const PLAYBACK: usize = 6;
pub const OUTPUT: usize = 7;
pub const DSP: usize = 8;
/// DSP › VST3 (Faz 38, `prefs_vst3`): listed under DSP, indented.
pub const VST3: usize = 9;
pub const LIBRARY: usize = 10;
/// The quick tag presets (Faz 45).
pub const TAGGING: usize = 11;
pub const LYRICS: usize = 12;
pub const ALBUM_ART: usize = 13;
pub const RADIO: usize = 14;
pub const INTEGRATIONS: usize = 15;
/// A component of its own (`prefs_shortcuts`), plugged in like Integrations.
pub const SHORTCUTS: usize = 16;
/// What `[plugins]` holds (Faz 30, `prefs_plugins`): shown, not edited.
pub const PLUGINS: usize = 17;
pub const ADVANCED: usize = 18;

/// Indent of a page listed under another one in the page list (96 DPI).
pub const SUBPAGE_INDENT: i32 = 12;

/// The page list indents page `page` by this much (96 DPI).
fn page_indent(page: usize) -> i32 {
    if matches!(page, FORMATTING | COLORS | TOOLBAR | MENUS | VST3) {
        SUBPAGE_INDENT
    } else {
        0
    }
}

/// Bottom row: OK · Cancel · Apply (read at layout time, §18).
fn bottom_labels() -> [&'static str; 3] {
    [t!("common.ok"), t!("common.cancel"), t!("common.apply")]
}

/// Library page: Add… · Remove · Rescan.
fn folder_labels() -> [&'static str; 3] {
    [
        t!("prefs.library.add"),
        t!("prefs.library.remove"),
        t!("prefs.library.rescan"),
    ]
}

/// The rows of a settings page (`None`: Toolbar, Menus, Library,
/// Integrations, Keyboard Shortcuts, Plugins).
fn form_rows(page: usize) -> Option<Vec<Row>> {
    Some(match page {
        GENERAL => pages::general(),
        DISPLAY => pages::display(),
        FORMATTING => pages::formatting(),
        PLAYBACK => pages::playback(),
        OUTPUT => pages::output(),
        DSP => pages::dsp(),
        TAGGING => pages::tagging(),
        LYRICS => pages::lyrics(),
        ALBUM_ART => pages::album_art(),
        RADIO => pages::radio(),
        ADVANCED => pages::advanced(),
        _ => return None,
    })
}

/// The page called `name` (case, spaces and hyphens ignored: `album-art`;
/// `shortcuts` for Keyboard Shortcuts).
pub fn page_index(name: &str) -> Option<usize> {
    let norm = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let n = norm(name);
    if n == "shortcuts" {
        return Some(SHORTCUTS);
    }
    if n == "colors" || n == "colours" {
        return Some(COLORS);
    }
    PAGES.iter().position(|p| norm(p) == n)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Folders,
    FolderButton(usize),
    Watch,
    Bottom(usize),
    /// A control of the Integrations page.
    Integ(Item),
    /// A control of the Keyboard Shortcuts page.
    Keys(KeyItem),
    /// A control of the Plugins page.
    Plugins(PluginItem),
    /// A control of the VST3 page.
    Vst3(Vst3Item),
    /// A control of the Toolbar or Menus page (Faz 41).
    Custom(CustomItem),
    /// A control of the Colors and Fonts page.
    Colors(ColorsItem),
    /// A control of the settings page shown.
    Form(Target),
}

pub struct PrefsWindow {
    pub d: DialogWin,
    folders: Vec<Folder>,
    selected: Option<usize>,
    /// "Watch for changes" as shown (applied with Apply / OK).
    watch: bool,
    /// The value in the database.
    watch_saved: bool,
    counts: Option<(u64, u64)>,
    bottom: Buttons,
    folder_buttons: Buttons,
    focus: Focus,
    /// Focus rectangles appear once the keyboard is used (as in Windows).
    cues: bool,
    watch_hover: bool,
    l: Layout,
    /// The page shown (index into `PAGES`).
    page: usize,
    integ: IntegrationsPage,
    /// The Keyboard Shortcuts page (its `[shortcuts]` joins the working copy
    /// with OK / Apply).
    keys: ShortcutsPage,
    /// The Plugins page.
    plugins: PluginsPage,
    /// The VST3 page.
    vst3: Vst3Page,
    /// The Toolbar and Menus pages (Faz 41): they edit the working copy.
    custom: CustomizePage,
    /// The Colors and Fonts page.
    colors: ColorsPage,
    /// The settings pages, by page index (`None` for the other pages).
    forms: Vec<Option<FormPage>>,
    /// Working and saved copy of the settings pages' values.
    work: Working,
    /// Devices, bit-perfect status, file type state.
    info: AppInfo,
    /// An open combo list and the row of its combo.
    menu: Option<(DialogMenu, usize)>,
    /// What `info.sample` was made from.
    sample_key: SampleKey,
}

#[derive(Default)]
struct Layout {
    pages: Rect,
    /// Right of the page list, above the bottom buttons.
    content: Rect,
    title: Rect,
    list: Rect,
    watch: Rect,
    stats: Rect,
}

impl PrefsWindow {
    pub fn open(owner: WindowId, env: &Env) -> Option<PrefsWindow> {
        let d = DialogWin::create(
            owner,
            t!("prefs.title"),
            (720, 520),
            (640, 480),
            true,
            env.t,
        )?;
        let integ = IntegrationsPage::new(d.win, env, d.scale);
        let plugins = PluginsPage::new(d.win, env, d.scale);
        let work = Working::new(form::default_values());
        let forms = (0..PAGES.len())
            .map(|p| {
                form_rows(p).map(|rows| {
                    let mut f = FormPage::new(rows);
                    f.attach(d.win, env, d.scale, &work.values);
                    f
                })
            })
            .collect();
        let mut w = PrefsWindow {
            d,
            folders: Vec::new(),
            selected: None,
            watch: true,
            watch_saved: true,
            counts: None,
            bottom: Buttons::new(&bottom_labels(), Some(0)),
            folder_buttons: Buttons::new(&folder_labels(), None),
            focus: Focus::Bottom(0),
            cues: false,
            watch_hover: false,
            l: Layout::default(),
            page: GENERAL,
            integ,
            keys: ShortcutsPage::new(),
            plugins,
            vst3: Vst3Page::new(),
            custom: CustomizePage::new(),
            colors: ColorsPage::new(env.t.dark),
            forms,
            work,
            info: AppInfo::default(),
            menu: None,
            sample_key: SampleKey::default(),
        };
        w.layout(env);
        w.update_enabled();
        if let Some(f) = w.form(GENERAL) {
            f.show(true);
        }
        w.d.win.show(window::Show::Normal);
        let first = w.first_focus(GENERAL);
        w.set_focus(first);
        Some(w)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
    }

    /// The theme or the interface language changed (`Gui::retheme_dialogs`):
    /// colours of the text boxes and the title bar, then [`Self::relabel`].
    pub fn retheme(&mut self, env: &Env) {
        let (win, s) = (self.d.win, self.d.scale);
        // Also relabels the page (cue banners, button labels).
        self.integ.retheme(win, env, s);
        self.plugins.retheme(win, env, s);
        for f in self.forms.iter_mut().flatten() {
            f.retheme(win, env, s);
        }
        if let Some((m, _)) = &self.menu {
            m.win().invalidate();
        }
        self.d.retheme(env.t);
        self.relabel(env);
    }

    /// The interface language changed (§18): the window title (a native text,
    /// set at creation), the text boxes' cue banners and the labels of every
    /// page in the new language, then a new layout — the label columns and
    /// the buttons follow their texts (the Integrations and Keyboard Shortcuts
    /// pages are laid out again with the others). Also done by
    /// [`Self::retheme`].
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("prefs.title"));
        self.integ.relabel();
        self.plugins.relabel();
        self.vst3.relabel();
        self.custom.relabel();
        self.colors.relabel();
        let lang = i18n::lang();
        for f in self.forms.iter_mut().flatten() {
            f.relabel(lang);
        }
        self.layout(env);
        self.d.win.invalidate();
    }

    /// The values of the settings pages as the application has them (when the
    /// window opens, and whenever they change elsewhere): unsaved edits stay
    /// on top of them (`prefs_form::merge_edits`).
    pub fn set_values(&mut self, values: PrefsValues) {
        // Keyboard Shortcuts keeps its unsaved edits the same way.
        if !self.keys.is_dirty() {
            self.keys.set(&values.settings.shortcuts);
        }
        self.plugins.set_config(&values.settings.plugins);
        self.work.rebase(values);
        self.custom.sync(&self.work.values);
        for f in self.forms.iter().flatten() {
            f.sync_edits(&self.work.values);
        }
        self.update_enabled();
        self.d.win.invalidate();
    }

    /// The appearance being edited (Faz 42): what the windows preview.
    pub fn appearance(&self) -> crate::config::settings::AppearanceSettings {
        self.work.values.settings.appearance.clone()
    }

    /// Colors and Fonts › Import… answered: the scheme into the working copy.
    pub fn import_scheme(&mut self, s: &crate::ui::appearance::Scheme) -> bool {
        let changed = self
            .colors
            .import(s, &mut self.work.values.settings.appearance);
        self.update_enabled();
        self.d.win.invalidate();
        changed
    }

    /// Colors and Fonts: the events its open list or picker takes (all of
    /// them while one is open), its keys and its drags; `None` for the rest.
    fn colors_event(&mut self, env: &Env, ev: &Event, out: &mut Vec<Action>) -> Option<isize> {
        let open = self.colors.overlay_open();
        let dragging = self.colors.dragging();
        let a = &mut self.work.values.settings.appearance;
        match *ev {
            Event::KeyDown { vk, mods, .. } => {
                let item = match self.focus {
                    Focus::Colors(item) => Some(item),
                    _ => None,
                };
                if !open && item.is_none() {
                    return None;
                }
                let c = self.colors.key(env.gfx, item, vk, mods.alt, a)?;
                if !open {
                    self.cues = true;
                }
                self.colors_change(c, out);
                Some(0)
            }
            Event::Char(ch) if open => {
                let c = self.colors.char(ch, a);
                self.colors_change(c, out);
                Some(0)
            }
            Event::MouseDown {
                button: MouseButton::Left,
                x,
                y,
                ..
            } if open => {
                if let Some((_, capture, c)) = self.colors.mouse_down(env.gfx, x, y, a) {
                    if capture {
                        self.d.win.set_capture();
                    }
                    self.colors_change(c, out);
                }
                self.d.win.focus();
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseMove { x, y, .. } if open || dragging => {
                let c = if dragging {
                    self.colors.drag_to(x, y, a)
                } else {
                    ColorsChange::None
                };
                if self.colors.hover_at(x, y) {
                    self.d.win.invalidate();
                }
                self.colors_change(c, out);
                Some(0)
            }
            Event::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                ..
            } if open || dragging => {
                window::WindowId::release_capture();
                let c = self.colors.mouse_up(x, y, a);
                self.colors_change(c, out);
                self.d.win.invalidate();
                Some(0)
            }
            Event::Wheel { delta, x, y, .. } if open => {
                if self.colors.wheel(delta) {
                    self.colors.hover_at(x, y);
                    self.d.win.invalidate();
                }
                Some(0)
            }
            _ => None,
        }
    }

    /// What the Colors and Fonts page did.
    fn colors_change(&mut self, c: ColorsChange, out: &mut Vec<Action>) {
        match c {
            ColorsChange::None => {}
            ColorsChange::Redraw => self.d.win.invalidate(),
            ColorsChange::Changed => {
                self.update_enabled();
                self.d.win.invalidate();
                out.push(Action::Prefs(PrefsCmd::PreviewAppearance));
            }
            ColorsChange::Command(cmd) => {
                self.d.win.invalidate();
                out.push(Action::Prefs(cmd));
            }
        }
    }

    /// Lyrics › Browse… answered (`PrefsCmd::PickLyricsFolder`): the folder
    /// goes into the global lyrics folder box (kept with OK / Apply).
    pub fn set_lyrics_folder(&mut self, path: std::path::PathBuf) {
        self.work.values.settings.lyrics.global_folder = path.to_string_lossy().into_owned();
        if let Some(f) = self.form(LYRICS) {
            f.sync_edits(&self.work.values);
        }
        self.update_enabled();
        self.d.win.invalidate();
    }

    /// Display › Formatting › Reset: the box shows the default pattern again
    /// (kept with OK / Apply).
    fn reset_format(&mut self, kind: FormatKind) {
        kind.set(
            &mut self.work.values.settings.display,
            kind.default_pattern(),
        );
        if let Some(f) = self.form(FORMATTING) {
            f.sync_edits(&self.work.values);
        }
        self.update_enabled();
        self.d.win.invalidate();
    }

    /// Display › Formatting: the playing or selected track for the previews
    /// (`Gui::apply`); cheap when `m` shows the same as before.
    pub fn set_format_sample(&mut self, m: &crate::app::model::Model) {
        let key = SampleKey::of(m);
        if key == self.sample_key {
            return;
        }
        self.sample_key = key;
        self.info.sample = Sample::of(m);
        if self.page == FORMATTING {
            self.d.win.invalidate();
        }
    }

    /// Output › Device: the active render endpoints.
    pub fn set_devices(&mut self, devices: Vec<DeviceInfo>) {
        self.info.devices = devices;
        self.d.win.invalidate();
    }

    /// Output › Device: the installed ASIO drivers (Faz 34).
    pub fn set_asio(&mut self, drivers: Vec<String>) {
        if self.info.asio != drivers {
            self.info.asio = drivers;
            self.d.win.invalidate();
        }
    }

    /// Output › ASIO: the loaded driver's buffer and latency (redrawn on a change).
    pub fn set_asio_status(&mut self, status: Option<crate::audio::asio::Status>) {
        if self.info.asio_status != status {
            self.info.asio_status = status;
            self.d.win.invalidate();
        }
    }

    /// The ASIO driver chosen on the Output page (applied or not): the one
    /// Control panel… opens.
    pub fn asio_driver(&self) -> Option<String> {
        self.work
            .values
            .settings
            .output
            .asio_driver()
            .map(str::to_owned)
    }

    /// Output › the bit-perfect status line (`Model::bit_perfect_text`).
    pub fn set_bit_perfect(&mut self, text: String) {
        self.info.bit_perfect = text;
        self.d.win.invalidate();
    }

    /// General › File types: whether the associations are registered.
    pub fn set_file_types(&mut self, registered: bool) {
        self.info.file_types = Some(registered);
        self.d.win.invalidate();
    }

    /// Keyboard Shortcuts: the global hotkeys Windows did not register
    /// (`Gui::apply_global_hotkeys`), for the error line.
    pub fn set_shortcut_failures(&mut self, failed: Vec<(Chord, String)>) {
        self.keys.set_failures(failed);
        self.d.win.invalidate();
    }

    /// A key for the Keyboard Shortcuts page: `Some` when the page used it
    /// (every key while it waits for a chord).
    fn shortcuts_key(&mut self, vk: u32, mods: Mods) -> Option<Option<isize>> {
        let focus = match self.focus {
            Focus::Keys(item) => item,
            _ if self.keys.capturing() => KeyItem::List,
            _ => return None,
        };
        let win = window::key_down(VK_LWIN) || window::key_down(VK_RWIN);
        if matches!(vk, VK_UP | VK_DOWN) {
            self.cues = true;
        }
        if !self.keys.key_down(focus, vk, mods, win) {
            return None;
        }
        self.update_enabled();
        self.d.win.invalidate();
        Some(Some(0))
    }

    /// Plugins page: the plugin processes' states (`PluginHost::status`).
    pub fn set_plugin_status(&mut self, status: Vec<crate::plugins::PluginStatus>) {
        self.plugins.set_status(status);
        if self.page == PLUGINS {
            self.d.win.invalidate();
        }
    }

    /// Plugins page: the settings file's path.
    pub fn set_config_path(&mut self, path: &str) {
        self.plugins.set_path(path);
    }

    /// VST3 page: the folders, the blacklist and what the scans found.
    pub fn set_vst3(&mut self, data: Vst3Data) {
        self.vst3.set_data(data);
        if let Focus::Vst3(item) = self.focus {
            if !self.vst3.focus_order().contains(&item) {
                self.focus = Focus::Vst3(Vst3Item::List);
            }
        }
        if self.page == VST3 {
            self.d.win.invalidate();
        }
    }

    /// VST3 page: what pressing `item` asks the application.
    fn vst3_press(&mut self, item: Vst3Item, out: &mut Vec<Action>) {
        if let Some(c) = self.vst3.press(item) {
            out.push(Action::Prefs(c));
        }
        self.d.win.invalidate();
    }

    /// Integrations page: the saved settings and the services' status.
    pub fn set_integrations(&mut self, values: integ::Values, status: integ::Status) {
        self.integ.set(values, status);
        self.update_enabled();
        self.d.win.invalidate();
    }

    /// Integrations page: a new status (connection, token check).
    pub fn set_integration_status(&mut self, status: integ::Status) {
        self.integ.set_status(status);
        self.update_enabled();
        self.d.win.invalidate();
    }

    /// The combo list popup, while open.
    pub fn popup(&self) -> Option<WindowId> {
        self.menu.as_ref().map(|(m, _)| m.win())
    }

    /// Paints the combo list popup.
    pub fn paint_popup(&mut self, env: &Env) {
        if let Some((m, _)) = self.menu.as_mut() {
            m.paint(env);
        }
    }

    fn form(&self, page: usize) -> Option<&FormPage> {
        self.forms.get(page).and_then(Option::as_ref)
    }

    /// Shows page `page` (`LIBRARY` for Library › Configure folders…,
    /// `INTEGRATIONS` from elsewhere, Ctrl+Tab).
    pub fn set_page(&mut self, page: usize) {
        if page >= PAGES.len() || page == self.page {
            return;
        }
        self.close_menu();
        self.colors.close_overlay();
        if let Some(f) = self.form(self.page) {
            f.show(false);
        }
        self.page = page;
        self.integ.show(page == INTEGRATIONS);
        self.keys.show(page == SHORTCUTS);
        self.plugins.show(page == PLUGINS);
        if let Some(f) = self.form(page) {
            f.show(true);
        }
        let first = self.first_focus(page);
        self.set_focus(first);
    }

    /// The control that gets the focus when `page` is shown.
    fn first_focus(&self, page: usize) -> Focus {
        match page {
            LIBRARY => Focus::Folders,
            INTEGRATIONS => Focus::Integ(
                self.integ
                    .focus_order()
                    .first()
                    .copied()
                    .unwrap_or(Item::ListenBrainz),
            ),
            SHORTCUTS => Focus::Keys(KeyItem::List),
            PLUGINS => Focus::Plugins(PluginItem::List),
            VST3 => Focus::Vst3(Vst3Item::List),
            TOOLBAR => Focus::Custom(CustomItem::Available),
            MENUS => Focus::Custom(CustomItem::Tree),
            COLORS => Focus::Colors(ColorsItem::Theme),
            _ => self
                .form(page)
                .and_then(|f| f.focus_order(&self.work.values).first().copied())
                .map_or(Focus::Bottom(0), Focus::Form),
        }
    }

    /// Moves the keyboard focus: to a text box, or back to the window.
    fn set_focus(&mut self, f: Focus) {
        self.focus = f;
        let edit = match f {
            Focus::Integ(i) => self.integ.focus_item(i),
            Focus::Plugins(i) => self.plugins.focus_item(i),
            Focus::Form(t) => self.form(self.page).is_some_and(|form| form.focus_edit(t)),
            _ => false,
        };
        if !edit {
            self.d.win.focus();
        }
        self.d.win.invalidate();
    }

    /// Ctrl+Tab / Ctrl+Shift+Tab.
    fn cycle_page(&mut self, back: bool) {
        let n = PAGES.len();
        self.set_page(if back {
            (self.page + n - 1) % n
        } else {
            (self.page + 1) % n
        });
    }

    fn page_at(&self, x: i32, y: i32) -> Option<usize> {
        let inner = self.l.pages.inset(1, 1, 1, 1);
        if !inner.contains(x, y) {
            return None;
        }
        let i = ((y - inner.y) / px(ROW, self.d.scale).max(1)) as usize;
        (i < PAGES.len()).then_some(i)
    }

    /// Hands the page's requests to the application.
    fn integ_actions(&mut self, acts: Vec<integ::IntegrationAction>, out: &mut Vec<Action>) {
        out.extend(acts.into_iter().map(Action::Integrations));
        self.update_enabled();
        self.d.win.invalidate();
    }

    fn integ_press(&mut self, item: Item, out: &mut Vec<Action>) {
        let mut acts = Vec::new();
        self.integ.press(item, &mut acts);
        self.integ_actions(acts, out);
    }

    /// Folder list from the library (watch flag: on unless every folder is off).
    pub fn set_folders(&mut self, folders: Vec<Folder>) {
        let watch = folders.is_empty() || folders.iter().any(|f| f.watch);
        if self.watch == self.watch_saved {
            self.watch = watch;
        }
        self.watch_saved = watch;
        self.selected = self.selected.filter(|&i| i < folders.len());
        self.folders = folders;
        self.update_enabled();
        self.d.win.invalidate();
    }

    pub fn set_counts(&mut self, tracks: u64, albums: u64) {
        self.counts = Some((tracks, albums));
        self.d.win.invalidate();
    }

    fn update_enabled(&mut self) {
        self.folder_buttons.disabled =
            vec![false, self.selected.is_none(), self.folders.is_empty()];
        let dirty = self.watch != self.watch_saved
            || self.integ.is_dirty()
            || self.keys.is_dirty()
            || self.work.is_dirty();
        self.bottom.disabled = vec![false, false, !dirty];
        // A disabled Apply hands the focus to OK (as in Properties).
        if self.focus == Focus::Bottom(2) && !dirty {
            self.focus = Focus::Bottom(0);
        }
        // A Keyboard Shortcuts button that became disabled (Remove, Reset all)
        // gives the focus to the list.
        if let Focus::Keys(item) = self.focus {
            if !self.keys.focus_order().contains(&item) {
                self.focus = Focus::Keys(KeyItem::List);
            }
        }
        // Toolbar / Menus: a button that became disabled hands the focus to
        // the page's first list.
        if let (Focus::Custom(item), Some(page)) = (self.focus, custom_page(self.page)) {
            let order = self.custom.focus_order(page);
            if !order.contains(&item) {
                self.focus = Focus::Custom(order[0]);
            }
        }
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        self.l = compute_layout(
            env.gfx,
            (self.d.w, self.d.h),
            s,
            &mut self.bottom,
            &mut self.folder_buttons,
        );
        self.integ.layout(env.gfx, self.l.content, s);
        self.keys.layout(env.gfx, self.l.content, s);
        self.plugins.layout(env.gfx, self.l.content, s);
        self.vst3.layout(env.gfx, self.l.content, s);
        self.custom.layout(env.gfx, self.l.content, s);
        self.custom.sync(&self.work.values);
        let client = Rect::new(0, 0, self.d.w, self.d.h);
        self.colors.layout(env.gfx, self.l.content, client, s);
        let measure = |t: &str, w: u16| env.gfx.measure(t, font(s, w)).ceil() as i32;
        for f in self.forms.iter_mut().flatten() {
            f.layout(&measure, self.l.content, s);
        }
    }

    fn folder_at(&self, x: i32, y: i32) -> Option<usize> {
        let inner = self.l.list.inset(1, 1, 1, 1);
        if !inner.contains(x, y) {
            return None;
        }
        let i = ((y - inner.y) / px(ROW, self.d.scale).max(1)) as usize;
        (i < self.folders.len()).then_some(i)
    }

    fn apply(&mut self, out: &mut Vec<Action>) {
        if self.watch != self.watch_saved {
            out.push(Action::SetWatch(self.watch));
            self.watch_saved = self.watch;
        }
        if let Some(a) = self.integ.take_save() {
            if let integ::IntegrationAction::Save(v) = &a {
                self.work.set_integrations(v);
            }
            out.push(Action::Integrations(a));
        }
        // Keyboard Shortcuts: its `[shortcuts]` goes with the working copy.
        if let Some(shortcuts) = self.keys.take_save() {
            self.work.values.settings.shortcuts = shortcuts;
        }
        if let Some(v) = self.work.take_save() {
            out.push(Action::PrefsSave(Box::new(v)));
        }
        self.update_enabled();
        self.d.win.invalidate();
    }

    fn bottom_press(&mut self, i: usize, out: &mut Vec<Action>) {
        match i {
            0 => {
                self.apply(out);
                out.push(Action::Close);
            }
            1 => out.push(Action::Close),
            _ => self.apply(out),
        }
    }

    fn folder_press(&mut self, i: usize, out: &mut Vec<Action>) {
        match i {
            0 => out.push(Action::PickFolder),
            1 => {
                if let Some(f) = self.selected.and_then(|k| self.folders.get(k)) {
                    out.push(Action::RemoveFolder(f.path.clone()));
                }
            }
            _ => out.push(Action::Rescan),
        }
    }

    /// After an edit on the Toolbar or Menus page (`changed`: the values).
    fn custom_changed(&mut self, changed: bool) {
        self.custom.sync(&self.work.values);
        if changed {
            self.update_enabled();
        }
        self.d.win.invalidate();
    }

    fn toggle_watch(&mut self) {
        self.watch = !self.watch;
        self.update_enabled();
        self.d.win.invalidate();
    }

    fn next_focus(&mut self, back: bool) {
        let mut order = Vec::new();
        match self.page {
            INTEGRATIONS => order.extend(self.integ.focus_order().into_iter().map(Focus::Integ)),
            SHORTCUTS => order.extend(self.keys.focus_order().into_iter().map(Focus::Keys)),
            PLUGINS => order.extend(self.plugins.focus_order().into_iter().map(Focus::Plugins)),
            VST3 => order.extend(self.vst3.focus_order().into_iter().map(Focus::Vst3)),
            TOOLBAR | MENUS => {
                let page = custom_page(self.page).unwrap_or(Which2::Toolbar);
                order.extend(self.custom.focus_order(page).into_iter().map(Focus::Custom));
            }
            COLORS => order.extend(self.colors.focus_order().into_iter().map(Focus::Colors)),
            LIBRARY => {
                order.push(Focus::Folders);
                for i in 0..self.folder_buttons.labels.len() {
                    if !self
                        .folder_buttons
                        .disabled
                        .get(i)
                        .copied()
                        .unwrap_or(false)
                    {
                        order.push(Focus::FolderButton(i));
                    }
                }
                order.push(Focus::Watch);
            }
            p => {
                if let Some(f) = self.form(p) {
                    order.extend(
                        f.focus_order(&self.work.values)
                            .into_iter()
                            .map(Focus::Form),
                    );
                }
            }
        }
        for i in 0..self.bottom.labels.len() {
            if !self.bottom.disabled.get(i).copied().unwrap_or(false) {
                order.push(Focus::Bottom(i));
            }
        }
        let cur = order.iter().position(|&f| f == self.focus).unwrap_or(0);
        let n = order.len();
        self.set_focus(
            order[if back {
                (cur + n - 1) % n
            } else {
                (cur + 1) % n
            }],
        );
    }

    /// Carries out what a settings page asked for.
    fn form_effect(&mut self, env: &Env, e: Effect, out: &mut Vec<Action>) {
        match e {
            Effect::None => {}
            Effect::Redraw => self.d.win.invalidate(),
            Effect::Changed => {
                self.update_enabled();
                self.d.win.invalidate();
            }
            Effect::Command(PrefsCmd::ResetFormat(kind)) => self.reset_format(kind),
            Effect::Command(c) => {
                if pages::quick_command(&c, &mut self.work.values) {
                    // Tagging's list: the page shows the preset now edited.
                    if let Some(f) = self.forms.get(self.page).and_then(Option::as_ref) {
                        f.sync_edits(&self.work.values);
                    }
                    self.update_enabled();
                } else {
                    out.push(Action::Prefs(c));
                }
                self.d.win.invalidate();
            }
            Effect::OpenCombo { row, keyboard } => self.open_combo(env, row, keyboard),
        }
    }

    /// Space / Enter on a control of the settings page.
    fn form_press(&mut self, env: &Env, t: Target, out: &mut Vec<Action>) {
        let PrefsWindow {
            forms, work, page, ..
        } = self;
        if let Some(f) = forms.get_mut(*page).and_then(Option::as_mut) {
            let e = f.press(t, &mut work.values);
            self.form_effect(env, e, out);
        }
    }

    fn open_combo(&mut self, env: &Env, row: usize, keyboard: bool) {
        if self.menu.is_some() {
            return;
        }
        let Some(f) = self.form(self.page) else {
            return;
        };
        let Some(menu) = f.combo_menu(row, &self.work.values, &self.info) else {
            return;
        };
        let anchor = f.rect(row);
        let cur = f.combo_index(row, &self.work.values, &self.info);
        let mut m = DialogMenu::open(self.d.win, menu, anchor, keyboard, env, self.d.scale);
        if keyboard {
            // The list opens on the entry shown.
            if let Some(level) = m.as_mut().and_then(|m| m.stack.levels.first_mut()) {
                level.hot = cur;
            }
        }
        self.menu = m.map(|m| (m, row));
        self.d.win.invalidate();
    }

    fn close_menu(&mut self) {
        if let Some((m, _)) = self.menu.take() {
            m.close();
            self.d.win.invalidate();
        }
    }

    /// Entry `i` of the open combo list was picked.
    fn choose(&mut self, row: usize, i: usize) {
        let PrefsWindow {
            forms,
            work,
            info,
            page,
            ..
        } = self;
        let e = forms
            .get_mut(*page)
            .and_then(Option::as_mut)
            .map(|f| f.choose(row, i, &mut work.values, info));
        if e == Some(Effect::Changed) {
            // A combo may set a text box (Display › Grouping preset).
            if let Some(f) = self.forms.get(self.page).and_then(Option::as_ref) {
                f.sync_edits(&self.work.values);
            }
            self.update_enabled();
        }
        self.d.win.invalidate();
    }

    pub fn on_event(&mut self, env: &Env, ev: Event, out: &mut Vec<Action>) -> Option<isize> {
        if let Some((m, row)) = self.menu.as_mut() {
            let row = *row;
            if let Some(o) = m.on_event(env, &ev) {
                match o {
                    Outcome::Invoke(Cmd::PrefsChoice(i)) => {
                        self.close_menu();
                        self.choose(row, usize::from(i));
                    }
                    Outcome::Invoke(_) | Outcome::Close => self.close_menu(),
                    _ => {}
                }
                return Some(0);
            }
            if let Event::Wheel { .. } = ev {
                return Some(0);
            }
        }
        if self.page == COLORS {
            if let Some(r) = self.colors_event(env, &ev, out) {
                return Some(r);
            }
        }
        match ev {
            Event::Paint => {
                self.paint(env);
                Some(0)
            }
            Event::Size {
                w, h, minimized, ..
            } => {
                if !minimized {
                    self.close_menu();
                    self.colors.close_overlay();
                    self.d.resized(w, h);
                    self.layout(env);
                }
                Some(0)
            }
            Event::DpiChanged { dpi } => {
                self.close_menu();
                self.colors.close_overlay();
                self.d.scale = dpi as f32 / 96.0;
                let (win, s) = (self.d.win, self.d.scale);
                self.integ.retheme(win, env, s);
                self.plugins.retheme(win, env, s);
                for f in self.forms.iter_mut().flatten() {
                    f.retheme(win, env, s);
                }
                self.layout(env);
                None
            }
            Event::Command { id, code, .. } if id == integ::TOKEN_ID || id == integ::CLIENT_ID => {
                if let Some(item) = self.integ.command(id, code) {
                    self.focus = Focus::Integ(item);
                }
                self.update_enabled();
                self.d.win.invalidate();
                Some(0)
            }
            Event::Command { id, code, .. } if id == plugins_page::PATH_ID => {
                if let Some(item) = self.plugins.command(code) {
                    self.focus = Focus::Plugins(item);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::Command { id, code, .. } => {
                let PrefsWindow { forms, work, .. } = self;
                let note = forms
                    .iter_mut()
                    .flatten()
                    .find_map(|f| f.command(id, code, &mut work.values))?;
                if note.focused {
                    self.focus = Focus::Form(note.target);
                }
                if note.changed {
                    self.update_enabled();
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::EditKey { vk, mods, .. } => match vk {
                VK_ESCAPE => {
                    out.push(Action::Close);
                    Some(0)
                }
                VK_RETURN => {
                    self.bottom_press(0, out);
                    Some(0)
                }
                VK_TAB => {
                    self.cues = true;
                    if mods.ctrl {
                        self.cycle_page(mods.shift);
                    } else {
                        self.next_focus(mods.shift);
                    }
                    Some(0)
                }
                _ => None,
            },
            Event::KeyDown { vk, mods, .. } => {
                // Keyboard Shortcuts first: while it waits for a chord it takes
                // every key (Esc, Enter, Alt chords) but a plain Tab.
                if self.page == SHORTCUTS {
                    if let Some(r) = self.shortcuts_key(vk, mods) {
                        return r;
                    }
                }
                if matches!(
                    vk,
                    VK_TAB
                        | VK_UP
                        | VK_DOWN
                        | VK_LEFT
                        | VK_RIGHT
                        | VK_PRIOR
                        | VK_NEXT
                        | VK_HOME
                        | VK_END
                ) {
                    self.cues = true;
                }
                if let Focus::Form(t) = self.focus {
                    let PrefsWindow {
                        forms,
                        work,
                        info,
                        page,
                        ..
                    } = self;
                    let used = forms
                        .get_mut(*page)
                        .and_then(Option::as_mut)
                        .and_then(|f| f.key(t, vk, mods, &mut work.values, info));
                    if let Some(e) = used {
                        self.form_effect(env, e, out);
                        return Some(0);
                    }
                }
                // Alt+F4 and the window menu stay with the system.
                if mods.alt {
                    return None;
                }
                if let Focus::Custom(item) = self.focus {
                    if !mods.ctrl {
                        if let Some(changed) = self.custom.key(item, vk, &mut self.work.values) {
                            self.custom_changed(changed);
                            return Some(0);
                        }
                    }
                }
                if self.focus == Focus::Plugins(PluginItem::List) && self.plugins.key(vk) {
                    self.d.win.invalidate();
                    return Some(0);
                }
                if self.focus == Focus::Vst3(Vst3Item::List) && self.vst3.key(vk) {
                    self.d.win.invalidate();
                    return Some(0);
                }
                match vk {
                    VK_ESCAPE => out.push(Action::Close),
                    VK_TAB if mods.ctrl => self.cycle_page(mods.shift),
                    VK_TAB => self.next_focus(mods.shift),
                    VK_RETURN => match self.focus {
                        Focus::FolderButton(i) => self.folder_press(i, out),
                        Focus::Bottom(i) => self.bottom_press(i, out),
                        Focus::Plugins(PluginItem::OpenFolder) => {
                            out.push(Action::Prefs(super::PrefsCmd::OpenDataFolder))
                        }
                        Focus::Integ(item @ (Item::Account | Item::Validate)) => {
                            self.integ_press(item, out)
                        }
                        Focus::Vst3(item @ Vst3Item::Button(_)) => self.vst3_press(item, out),
                        Focus::Form(t) if self.form(self.page).is_some_and(|f| f.is_button(t)) => {
                            self.form_press(env, t, out)
                        }
                        _ => self.bottom_press(0, out),
                    },
                    VK_SPACE => match self.focus {
                        Focus::FolderButton(i) => self.folder_press(i, out),
                        Focus::Bottom(i) => self.bottom_press(i, out),
                        Focus::Watch => self.toggle_watch(),
                        Focus::Integ(item) => self.integ_press(item, out),
                        Focus::Form(t) => {
                            self.cues = true;
                            self.form_press(env, t, out)
                        }
                        Focus::Plugins(PluginItem::OpenFolder) => {
                            out.push(Action::Prefs(super::PrefsCmd::OpenDataFolder))
                        }
                        Focus::Vst3(item) => self.vst3_press(item, out),
                        Focus::Folders
                        | Focus::Keys(_)
                        | Focus::Plugins(_)
                        | Focus::Custom(_)
                        | Focus::Colors(_) => {}
                    },
                    VK_UP | VK_DOWN if self.focus == Focus::Folders && !self.folders.is_empty() => {
                        let n = self.folders.len();
                        let cur = self.selected.unwrap_or(0);
                        self.selected = Some(if vk == VK_UP {
                            cur.saturating_sub(1)
                        } else {
                            (cur + 1).min(n - 1)
                        });
                        self.update_enabled();
                        self.d.win.invalidate();
                    }
                    VK_DELETE if self.focus == Focus::Folders => self.folder_press(1, out),
                    _ => {}
                }
                Some(0)
            }
            // Keyboard Shortcuts while it waits for a chord: the held modifiers
            // shown change, and releasing Alt must not open the window menu.
            Event::KeyUp { .. } if self.page == SHORTCUTS && self.keys.capturing() => {
                let win = window::key_down(VK_LWIN) || window::key_down(VK_RWIN);
                if self.keys.key_up(window::current_mods(), win) {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::Char(c) => {
                if let Focus::Form(t) = self.focus {
                    let PrefsWindow {
                        forms,
                        work,
                        info,
                        page,
                        ..
                    } = self;
                    if let Some(f) = forms.get_mut(*page).and_then(Option::as_mut) {
                        let e = f.char(t, c, &mut work.values, info);
                        self.form_effect(env, e, out);
                    }
                }
                Some(0)
            }
            // Alt+letter has nothing to open here: no beep.
            Event::SysChar(c) if c != ' ' => Some(0),
            Event::MouseMove { x, y, .. } => {
                let mut dirty = self.bottom.hover_at(x, y);
                match self.page {
                    INTEGRATIONS => dirty |= self.integ.hover_at(x, y),
                    SHORTCUTS => dirty |= self.keys.hover_at(x, y),
                    PLUGINS => dirty |= self.plugins.hover_at(x, y),
                    VST3 => dirty |= self.vst3.hover_at(x, y),
                    TOOLBAR | MENUS => {
                        if let Some(page) = custom_page(self.page) {
                            dirty |= self.custom.hover_at(page, x, y);
                        }
                    }
                    COLORS => dirty |= self.colors.hover_at(x, y),
                    LIBRARY => {
                        dirty |= self.folder_buttons.hover_at(x, y);
                        let wh = self.l.watch.contains(x, y);
                        if wh != self.watch_hover {
                            self.watch_hover = wh;
                            dirty = true;
                        }
                    }
                    p => {
                        let s = self.d.scale;
                        let PrefsWindow { forms, work, .. } = self;
                        if let Some(f) = forms.get_mut(p).and_then(Option::as_mut) {
                            let e = if f.dragging() {
                                f.drag_to(x, &mut work.values, s)
                            } else {
                                Effect::None
                            };
                            dirty |= f.hover_at(x, y, &work.values);
                            self.form_effect(env, e, out);
                        }
                    }
                }
                if dirty {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.bottom.hover = None;
                self.folder_buttons.hover = None;
                self.watch_hover = false;
                self.integ.leave();
                self.keys.leave();
                self.plugins.leave();
                self.vst3.leave();
                self.custom.leave();
                self.colors.leave();
                for f in self.forms.iter_mut().flatten() {
                    f.leave();
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseDown {
                button: MouseButton::Left,
                x,
                y,
                double,
                ..
            } => {
                let mut keep_focus = false;
                let mut effect = Effect::None;
                // A click outside the page ends a shortcut capture.
                if !self.l.content.contains(x, y) {
                    self.keys.end_capture();
                }
                if let Some(i) = self.bottom.at(x, y) {
                    self.bottom.pressed = Some(i);
                    self.bottom.hover = Some(i);
                    self.focus = Focus::Bottom(i);
                    self.d.win.set_capture();
                } else if let Some(p) = self.page_at(x, y) {
                    self.set_page(p);
                    keep_focus = true;
                } else if self.page == INTEGRATIONS {
                    let mut acts = Vec::new();
                    if let Some((item, capture)) = self.integ.mouse_down(x, y, &mut acts) {
                        self.focus = Focus::Integ(item);
                        keep_focus = matches!(item, Item::Token | Item::ClientId);
                        if capture {
                            self.d.win.set_capture();
                        }
                    }
                    self.integ_actions(acts, out);
                } else if self.page == SHORTCUTS {
                    if let Some((item, capture)) = self.keys.mouse_down(x, y, double) {
                        self.focus = Focus::Keys(item);
                        if capture {
                            self.d.win.set_capture();
                        }
                    }
                    self.update_enabled();
                } else if let Some(page) = custom_page(self.page) {
                    let hit = self
                        .custom
                        .mouse_down(page, x, y, double, &mut self.work.values);
                    if let Some((item, capture, changed)) = hit {
                        self.focus = Focus::Custom(item);
                        if capture {
                            self.d.win.set_capture();
                        }
                        self.custom_changed(changed);
                    }
                } else if self.page == PLUGINS {
                    if let Some((item, capture)) = self.plugins.mouse_down(x, y) {
                        self.focus = Focus::Plugins(item);
                        keep_focus = item == PluginItem::Path;
                        if capture {
                            self.d.win.set_capture();
                        }
                    }
                } else if self.page == VST3 {
                    if let Some((item, capture, cmd)) = self.vst3.mouse_down(x, y) {
                        self.focus = Focus::Vst3(item);
                        if capture {
                            self.d.win.set_capture();
                        }
                        if let Some(c) = cmd {
                            out.push(Action::Prefs(c));
                        }
                    }
                } else if self.page == COLORS {
                    let a = &mut self.work.values.settings.appearance;
                    if let Some((item, capture, c)) = self.colors.mouse_down(env.gfx, x, y, a) {
                        if let Some(item) = item {
                            self.focus = Focus::Colors(item);
                        }
                        if capture {
                            self.d.win.set_capture();
                        }
                        self.colors_change(c, out);
                    }
                } else if self.page == LIBRARY {
                    if let Some(i) = self.folder_buttons.at(x, y) {
                        self.folder_buttons.pressed = Some(i);
                        self.folder_buttons.hover = Some(i);
                        self.focus = Focus::FolderButton(i);
                        self.d.win.set_capture();
                    } else if self.l.watch.contains(x, y) {
                        self.focus = Focus::Watch;
                        self.toggle_watch();
                    } else if self.l.list.contains(x, y) {
                        self.focus = Focus::Folders;
                        self.selected = self.folder_at(x, y);
                        self.update_enabled();
                    }
                } else {
                    let s = self.d.scale;
                    let PrefsWindow {
                        forms, work, page, ..
                    } = self;
                    if let Some(f) = forms.get_mut(*page).and_then(Option::as_mut) {
                        if let Some((t, e, capture)) = f.mouse_down(x, y, &mut work.values, s) {
                            keep_focus = f.is_edit(t);
                            self.focus = Focus::Form(t);
                            if capture {
                                self.d.win.set_capture();
                            }
                            effect = e;
                        }
                    }
                }
                if !keep_focus {
                    self.d.win.focus();
                }
                // After the focus moved: a combo's list takes the mouse capture.
                self.form_effect(env, effect, out);
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                window::WindowId::release_capture();
                if let Some(i) = self.bottom.release(x, y) {
                    self.bottom_press(i, out);
                }
                match self.page {
                    INTEGRATIONS => {
                        let mut acts = Vec::new();
                        self.integ.mouse_up(x, y, &mut acts);
                        self.integ_actions(acts, out);
                    }
                    SHORTCUTS => {
                        self.keys.mouse_up(x, y);
                        self.update_enabled();
                    }
                    PLUGINS => {
                        if self.plugins.mouse_up(x, y) {
                            out.push(Action::Prefs(super::PrefsCmd::OpenDataFolder));
                        }
                    }
                    VST3 => {
                        if let Some(c) = self.vst3.mouse_up(x, y) {
                            out.push(Action::Prefs(c));
                        }
                    }
                    TOOLBAR | MENUS => {
                        let changed = self.custom.mouse_up(x, y, &mut self.work.values);
                        self.custom_changed(changed);
                    }
                    COLORS => {
                        let a = &mut self.work.values.settings.appearance;
                        let c = self.colors.mouse_up(x, y, a);
                        self.colors_change(c, out);
                    }
                    LIBRARY => {
                        if let Some(i) = self.folder_buttons.release(x, y) {
                            self.folder_press(i, out);
                        }
                    }
                    p => {
                        let PrefsWindow { forms, work, .. } = self;
                        if let Some(f) = forms.get_mut(p).and_then(Option::as_mut) {
                            let e = f.mouse_up(x, y, &mut work.values);
                            self.form_effect(env, e, out);
                        }
                    }
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::Wheel { delta, x, y, .. } if self.page == SHORTCUTS => {
                let lines = window::wheel_scroll_lines().clamp(1, 20) as i32;
                self.keys.wheel(delta, lines);
                self.keys.hover_at(x, y);
                self.d.win.invalidate();
                Some(0)
            }
            Event::Wheel { delta, x, y, .. } if self.page == VST3 => {
                self.vst3
                    .wheel(delta, window::wheel_scroll_lines().clamp(1, 20));
                self.vst3.hover_at(x, y);
                self.d.win.invalidate();
                Some(0)
            }
            Event::Wheel { delta, x, y, .. } if custom_page(self.page).is_some() => {
                let page = custom_page(self.page).unwrap_or(Which2::Toolbar);
                let lines = window::wheel_scroll_lines().clamp(1, 20);
                self.custom.wheel(page, delta, lines, x, y);
                self.custom.hover_at(page, x, y);
                self.d.win.invalidate();
                Some(0)
            }
            Event::Wheel { delta, x, y, .. } if self.page == PLUGINS => {
                self.plugins
                    .wheel(delta, window::wheel_scroll_lines().clamp(1, 20));
                self.plugins.hover_at(x, y);
                self.d.win.invalidate();
                Some(0)
            }
            Event::Wheel { delta, x, y, .. } => {
                let focus = match self.focus {
                    Focus::Form(t) => Some(t),
                    _ => None,
                };
                let PrefsWindow {
                    forms, work, page, ..
                } = self;
                if let Some(f) = forms.get_mut(*page).and_then(Option::as_mut) {
                    let e = f.wheel(delta, x, y, focus, &mut work.values);
                    self.form_effect(env, e, out);
                }
                Some(0)
            }
            Event::CaptureLost => {
                self.bottom.pressed = None;
                self.folder_buttons.pressed = None;
                self.integ.cancel_press();
                self.keys.cancel_press();
                self.plugins.cancel_press();
                self.vst3.cancel_press();
                self.custom.cancel_press();
                self.colors.cancel_press();
                for f in self.forms.iter_mut().flatten() {
                    f.cancel();
                }
                self.d.win.invalidate();
                Some(0)
            }
            // Leaving the window ends a shortcut capture.
            Event::KillFocus if self.keys.capturing() => {
                self.keys.end_capture();
                self.d.win.invalidate();
                Some(0)
            }
            Event::SetFocus | Event::KillFocus => {
                self.d.win.invalidate();
                Some(0)
            }
            Event::Close => {
                out.push(Action::Close);
                Some(0)
            }
            _ => None,
        }
    }

    fn paint(&mut self, env: &Env) {
        let has_focus = self.d.win.has_focus();
        let edit_focus = !has_focus
            && match self.focus {
                Focus::Integ(Item::Token | Item::ClientId) => self.page == INTEGRATIONS,
                Focus::Plugins(PluginItem::Path) => self.page == PLUGINS,
                Focus::Form(_) => self.form(self.page).is_some_and(FormPage::edit_has_focus),
                _ => false,
            };
        let PrefsWindow {
            d,
            folders,
            selected,
            watch,
            counts,
            bottom,
            folder_buttons,
            focus,
            cues,
            watch_hover,
            l,
            page,
            integ,
            keys,
            plugins,
            vst3,
            custom,
            colors,
            forms,
            work,
            info,
            menu,
            ..
        } = self;
        let p = Paint {
            folders,
            selected: *selected,
            watch: *watch,
            counts: *counts,
            bottom,
            folder_buttons,
            focus: *focus,
            has_focus,
            cues: *cues && has_focus,
            watch_hover: *watch_hover,
            l,
            page: *page,
            integ,
            keys,
            plugins,
            vst3,
            custom,
            colors,
            form: forms.get(*page).and_then(Option::as_ref),
            values: &work.values,
            info,
            open_combo: menu.as_ref().map(|(_, row)| *row),
            active: has_focus || edit_focus,
            texts: false,
            size: (d.w, d.h),
            scale: d.scale,
        };
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

/// The page list of a client area of `w`×`h` at scale `s` (§7.7: 180 px wide,
/// 12 px from the edges, above the bottom buttons).
fn pages_rect((_, h): (i32, i32), s: f32) -> Rect {
    let pad = px(PAD, s);
    let row_y = h - pad - px(BUTTON_H, s);
    Rect::new(pad, pad, px(LIST_W, s), (row_y - 2 * pad).max(0))
}

/// The area of the page shown: right of the page list, above the bottom
/// buttons.
pub(super) fn content_rect((w, h): (i32, i32), s: f32) -> Rect {
    let pad = px(PAD, s);
    let pages = pages_rect((w, h), s);
    let x = pages.right() + pad;
    Rect::new(x, pad, (w - x - pad).max(0), pages.h)
}

/// The layout for a client area of `w`×`h`; the buttons get their labels in
/// the interface language first (§18).
fn compute_layout(
    gfx: &Gfx,
    (w, h): (i32, i32),
    s: f32,
    bottom: &mut Buttons,
    folder_buttons: &mut Buttons,
) -> Layout {
    let pad = px(PAD, s);
    let bh = px(BUTTON_H, s);
    let row_y = h - pad - bh;
    bottom.labels = bottom_labels().to_vec();
    folder_buttons.labels = folder_labels().to_vec();
    bottom.layout(gfx, Rect::new(pad, row_y, (w - 2 * pad).max(0), bh), s);
    let pages = pages_rect((w, h), s);
    let content = content_rect((w, h), s);
    let (x, cw) = (content.x, content.w);
    let gap = px(GAP, s);
    let title = Rect::new(x, pad, cw, px(ROW, s));
    let list = Rect::new(x, title.bottom() + gap, cw, px(ROW, s) * 10 + 2);
    let by = list.bottom() + gap;
    // Add… · Remove · Rescan, left-aligned under the list.
    let mut bx = x;
    folder_buttons.rects = folder_buttons
        .labels
        .iter()
        .map(|label| {
            let bw = controls::button_width(gfx, label, s);
            let r = Rect::new(bx, by, bw, bh);
            bx += bw + gap;
            r
        })
        .collect();
    let watch = Rect::new(x, by + bh + gap, cw, px(CHECK_ROW, s));
    let stats = Rect::new(x, watch.bottom() + gap, cw, px(ROW, s));
    Layout {
        pages,
        content,
        title,
        list,
        watch,
        stats,
    }
}

/// Everything the window draws (shared by the window and snapshot mode).
struct Paint<'a> {
    folders: &'a [Folder],
    selected: Option<usize>,
    watch: bool,
    counts: Option<(u64, u64)>,
    bottom: &'a Buttons,
    folder_buttons: &'a Buttons,
    focus: Focus,
    has_focus: bool,
    cues: bool,
    watch_hover: bool,
    l: &'a Layout,
    page: usize,
    integ: &'a IntegrationsPage,
    keys: &'a ShortcutsPage,
    plugins: &'a PluginsPage,
    vst3: &'a Vst3Page,
    custom: &'a CustomizePage,
    colors: &'a ColorsPage,
    /// The settings page shown, if it is one.
    form: Option<&'a FormPage>,
    values: &'a PrefsValues,
    info: &'a AppInfo,
    open_combo: Option<usize>,
    /// The window or one of its text boxes has the keyboard focus.
    active: bool,
    /// Snapshot mode: draw the text boxes' text.
    texts: bool,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    let l = p.l;
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    // Page list.
    c.fill(l.pages, t.surface);
    c.frame(l.pages, t.line, 1);
    let row = px(ROW, s);
    let lang = i18n::lang();
    for i in 0..PAGES.len() {
        let name = page_title(lang, i);
        let r = Rect::new(
            l.pages.x + 1,
            l.pages.y + 1 + i as i32 * row,
            l.pages.w - 2,
            row,
        );
        let selected = i == p.page;
        if selected {
            c.fill(
                r,
                if p.active {
                    t.selection
                } else {
                    t.selection_inactive
                },
            );
        }
        let color = if selected && p.active {
            t.selection_text
        } else {
            t.text
        };
        let indent = px(6 + page_indent(i), s);
        cx.text(name, r.inset(0, px(6, s), 0, indent), color);
    }
    let bf = match p.focus {
        Focus::Bottom(i) if p.cues => Some(i),
        _ => None,
    };
    match p.page {
        INTEGRATIONS => {
            let focus = match p.focus {
                Focus::Integ(item) if p.cues || matches!(item, Item::Token | Item::ClientId) => {
                    Some(item)
                }
                _ => None,
            };
            p.integ.paint(&cx, focus, p.texts);
        }
        LIBRARY => paint_library(&cx, p),
        SHORTCUTS => {
            let focus = match p.focus {
                Focus::Keys(item) if p.has_focus => Some(item),
                _ => None,
            };
            p.keys.paint(&cx, focus, p.cues);
        }
        PLUGINS => {
            let focus = match p.focus {
                Focus::Plugins(item) => Some(item),
                _ => None,
            };
            p.plugins.paint(&cx, focus, p.cues, p.has_focus, p.texts);
        }
        VST3 => {
            let focus = match p.focus {
                Focus::Vst3(item) => Some(item),
                _ => None,
            };
            p.vst3.paint(&cx, focus, p.cues, p.has_focus);
        }
        TOOLBAR | MENUS => {
            let focus = match p.focus {
                Focus::Custom(item) => Some(item),
                _ => None,
            };
            let page = custom_page(p.page).unwrap_or(Which2::Toolbar);
            p.custom
                .paint(&cx, page, focus, p.cues, p.has_focus, p.values);
        }
        COLORS => {
            let focus = match p.focus {
                Focus::Colors(item) => Some(item),
                _ => None,
            };
            let a = &p.values.settings.appearance;
            p.colors.paint(&cx, a, focus, p.cues, p.has_focus);
        }
        _ => {
            if let Some(f) = p.form {
                f.paint(
                    &cx,
                    &FormPaint {
                        values: p.values,
                        info: p.info,
                        focus: match p.focus {
                            Focus::Form(t) => Some(t),
                            _ => None,
                        },
                        cues: p.cues,
                        active: p.has_focus,
                        open_combo: p.open_combo,
                        texts: p.texts,
                    },
                );
            }
        }
    }
    p.bottom.draw(&cx, bf);
    if p.page == COLORS {
        p.colors.paint_overlay(&cx, &p.values.settings.appearance);
    }
}

fn paint_library(cx: &Ctx, p: &Paint) {
    let (c, t, s, l) = (cx.c, cx.t, cx.s, p.l);
    let row = px(ROW, s);
    cx.c.text(
        t!("prefs.library.folders"),
        l.title,
        &cx.style_w(t.text, W_SEMIBOLD),
    );
    c.fill(l.list, t.surface);
    c.frame(l.list, t.line, 1);
    let inner = l.list.inset(1, 1, 1, 1);
    let list_active = p.has_focus && p.focus == Focus::Folders;
    c.push_clip(inner);
    for (i, f) in p.folders.iter().enumerate() {
        let r = Rect::new(inner.x, inner.y + i as i32 * row, inner.w, row);
        let sel = p.selected == Some(i);
        if sel {
            c.fill(
                r,
                if list_active {
                    t.selection
                } else {
                    t.selection_inactive
                },
            );
        }
        let color = if sel && list_active {
            t.selection_text
        } else {
            t.text
        };
        cx.text(&f.path, r.inset(0, px(6, s), 0, px(6, s)), color);
    }
    c.pop_clip();
    if p.cues && p.focus == Focus::Folders {
        c.dotted_frame(inner, t.text);
    }
    let fb = match p.focus {
        Focus::FolderButton(i) if p.cues => Some(i),
        _ => None,
    };
    p.folder_buttons.draw(cx, fb);
    controls::draw_checkbox(
        cx,
        l.watch,
        t!("prefs.library.watch"),
        CheckLook {
            checked: p.watch,
            hover: p.watch_hover,
            focused: p.cues && p.focus == Focus::Watch,
            disabled: false,
        },
    );
    if let Some((tracks, albums)) = p.counts {
        let stats = t!(
            "prefs.library.stats",
            tracks = format_thousands(tracks),
            albums = format_thousands(albums)
        );
        cx.text(&stats, l.stats, t.text_secondary);
    }
}

/// Snapshot mode (`--dialog preferences[:Page[:variant]]`, §20.2; pages by name
/// without case, spaces and hyphens: `album-art`, `keyboard-shortcuts`;
/// `preferences:Integrations:nokey`, `preferences:keyboard-shortcuts[:capture |
/// :conflict]`): the window at its default size, focused, on page `page`
/// (General when empty) with demo values — `folders` (the first one selected)
/// on Library, the demo accounts on Integrations, the demo shortcuts, the demo
/// `[plugins]` with a plugin process in every state on Plugins, the first
/// control of a settings page focused; `preferences:Output:asio` with demo
/// ASIO drivers, one chosen and playing, `preferences:Output:asio-list` with
/// the device list open on them (Faz 34).
pub fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    page: &str,
    folders: &[Folder],
    counts: Option<(u64, u64)>,
) -> Result<BitmapTarget, String> {
    let (page, variant) = page.split_once(':').unwrap_or((page, ""));
    let index = match page_index(page) {
        Some(i) => i,
        None if page.trim().is_empty() => GENERAL,
        None => {
            return Err(format!(
                "preferences page {page:?} is not available (pages: {})",
                PAGES.join(", ")
            ))
        }
    };
    let (w, h) = (px(720, scale), px(520, scale));
    let mut bottom = Buttons::new(&bottom_labels(), Some(0));
    let mut folder_buttons = Buttons::new(&folder_labels(), None);
    let l = compute_layout(gfx, (w, h), scale, &mut bottom, &mut folder_buttons);
    let selected = (!folders.is_empty()).then_some(0);
    folder_buttons.disabled = vec![false, selected.is_none(), folders.is_empty()];
    bottom.disabled = vec![false, false, true];
    let mut integ = IntegrationsPage::detached();
    if index == INTEGRATIONS {
        let (values, status) = demo_integrations(variant.trim().eq_ignore_ascii_case("nokey"));
        integ.set(values, status);
        integ.layout(gfx, l.content, scale);
    }
    let mut keys = ShortcutsPage::new();
    if index == SHORTCUTS {
        keys.layout(gfx, l.content, scale);
        demo_shortcuts(&mut keys, variant.trim())?;
        bottom.disabled = vec![false, false, !keys.is_dirty()];
    }
    let mut plugins = PluginsPage::detached();
    if index == PLUGINS {
        plugins.set_config(&crate::app::plugins::demo_config());
        plugins.set_status(crate::app::plugins::demo_status());
        plugins.set_path(crate::app::plugins::DEMO_CONFIG_PATH);
        plugins.layout(gfx, l.content, scale);
    }
    let mut vst3 = Vst3Page::new();
    if index == VST3 {
        vst3.set_data(super::prefs_vst3::demo_data());
        vst3.layout(gfx, l.content, scale);
        // The blacklisted plugin selected: Re-enable is on.
        vst3.select(4);
    }
    let variant = variant.trim().to_ascii_lowercase();
    let mut custom = CustomizePage::new();
    custom.layout(gfx, l.content, scale);
    let asio = index == OUTPUT && variant.starts_with("asio");
    let (mut values, info) = if asio {
        demo_asio()
    } else {
        (demo_values(), demo_info())
    };
    // Faz 41: a customized toolbar and menus, an item of each list selected
    // (`default`: as installed).
    if let Some(page) = custom_page(index) {
        if variant == "default" {
            custom.sync(&values);
        } else {
            let row = if variant == "row" {
                "row.convert"
            } else {
                "file.exit"
            };
            demo_custom(&mut custom, page, &mut values, row);
            bottom.disabled = vec![false, false, false];
        }
    }
    if index == FORMATTING && variant == "error" {
        demo_format_errors(&mut values);
    }
    // Tagging (Faz 45): the demo quick tags, the first one bound to a key;
    // `empty`: none yet; `second`: the second preset edited.
    if index == TAGGING && variant != "empty" {
        values.settings.tagging.quick = crate::app::quick_tags::demo();
        values
            .settings
            .shortcuts
            .keys
            .insert("Ctrl+Alt+1".into(), "tags.quick.1".into());
        if variant == "second" {
            values.quick_sel.0 = 1;
        }
    }
    // Colors and Fonts (Faz 42): see `demo_colors`; the window is drawn with
    // the scheme edited when it is the theme shown (the live preview).
    let mut colors = ColorsPage::new(t.dark);
    let preview;
    let t = if index == COLORS {
        demo_colors(gfx, &mut colors, &variant, &mut values.settings.appearance);
        colors.layout(gfx, l.content, Rect::new(0, 0, w, h), scale);
        colors.demo_open(gfx, &variant, &mut values.settings.appearance);
        let a = &values.settings.appearance;
        bottom.disabled = vec![false, false, *a == Default::default()];
        let set = crate::ui::appearance::ColorSet::from_table(a.colors(t.dark));
        preview = crate::ui::appearance::tokens_with(t.dark, &set);
        if set.is_empty() {
            t
        } else {
            &preview
        }
    } else {
        t
    };
    let form = form_rows(index).map(|rows| {
        let mut f = FormPage::new(rows);
        let measure = |s: &str, wt: u16| gfx.measure(s, font(scale, wt)).ceil() as i32;
        f.layout(&measure, l.content, scale);
        f
    });
    // `asio-list`: the Device list open below its combo, on the chosen driver.
    let list = form
        .as_ref()
        .filter(|_| variant == "asio-list")
        .and_then(|f| {
            let row = f
                .rows()
                .iter()
                .position(|r| r.label_in(Lang::En) == "Device:")?;
            let menu = f.combo_menu(row, &values, &info)?;
            let measure = |t: &str, wt: u16| gfx.measure(t, font(scale, wt));
            let bounds = Rect::new(0, 0, w, h);
            let mut stack = Stack::open(menu, Anchor::Below(f.rect(row)), bounds, scale, &measure);
            let level = stack.levels.first_mut()?;
            level.hot = f.combo_index(row, &values, &info);
            Some((row, level.clone()))
        });
    let focus = match index {
        TOOLBAR => Focus::Custom(CustomItem::Current),
        MENUS => Focus::Custom(CustomItem::Tree),
        INTEGRATIONS => Focus::Integ(Item::LastFm),
        SHORTCUTS => Focus::Keys(KeyItem::List),
        PLUGINS => Focus::Plugins(PluginItem::List),
        VST3 => Focus::Vst3(Vst3Item::List),
        COLORS => Focus::Colors(ColorsItem::Theme),
        LIBRARY => Focus::Folders,
        _ => form
            .as_ref()
            .and_then(|f| f.focus_order(&values).first().copied())
            .map_or(Focus::Bottom(0), Focus::Form),
    };
    let p = Paint {
        folders,
        selected,
        watch: folders.is_empty() || folders.iter().any(|f| f.watch),
        counts,
        bottom: &bottom,
        folder_buttons: &folder_buttons,
        focus,
        has_focus: true,
        cues: false,
        watch_hover: false,
        l: &l,
        page: index,
        integ: &integ,
        keys: &keys,
        plugins: &plugins,
        vst3: &vst3,
        custom: &custom,
        colors: &colors,
        form: form.as_ref(),
        values: &values,
        info: &info,
        open_combo: list.as_ref().map(|(row, _)| *row),
        active: true,
        texts: true,
        size: (w, h),
        scale,
    };
    let target = gfx
        .bitmap_target(w as u32, h as u32)
        .map_err(|e| e.to_string())?;
    target
        .draw(gfx, |c| {
            paint(c, t, &p);
            if let Some((_, level)) = &list {
                let cx = Ctx::new(c, t, scale);
                crate::ui::menu::draw(&cx, &level.menu, &level.layout, level.hot, false);
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(target)
}

/// The Toolbar / Menus page of page index `page`.
fn custom_page(page: usize) -> Option<Which2> {
    match page {
        TOOLBAR => Some(Which2::Toolbar),
        MENUS => Some(Which2::Menus),
        _ => None,
    }
}

/// Snapshot data of the Toolbar and Menus pages (Faz 41): Mute, A-B loop and
/// Equalizer after Next, large icons; File › Add location… and the row
/// menu's Convert… hidden; the toolbar's Mute and the tree's item `row`
/// (an id) selected.
fn demo_custom(page: &mut CustomizePage, which: Which2, v: &mut PrefsValues, row: &str) {
    use crate::ui::tools::{Tool, ToolbarConfig};
    let mut c = ToolbarConfig::default();
    c.items
        .splice(5..5, [Tool::Mute, Tool::AbLoop, Tool::Equalizer]);
    c.large = true;
    v.settings.toolbar = c.to_settings();
    v.settings.menus.hidden = vec!["file.add_location".into(), "row.convert".into()];
    page.sync(v);
    match which {
        Which2::Toolbar => {
            page.select(1, 5, v);
            page.select(0, 0, v);
        }
        Which2::Menus => {
            let exit = page
                .rows()
                .iter()
                .position(|r| matches!(r, super::prefs_custom::TreeRow::Item(e) if e.id == row));
            if let Some(i) = exit {
                page.select(2, i, v);
            }
        }
    }
}

/// Snapshot values of Colors and Fonts (`preferences:colors-and-fonts:<v>`,
/// words joined by `-`): `dark` edits the dark theme; `paper`, `graphite` and
/// `hc` (high contrast) put that scheme on the theme edited; `custom` a
/// scheme of its own (accent, stripes, playing track); `contrast` grey text
/// (the low-contrast note); `fontset` other fonts (Georgia at 120 %, an
/// 11 pt playlist, Consolas for format strings). `picker`, `fonts` and
/// `scheme` open the accent's picker, the interface font list (typed "se")
/// or the scheme list (`ColorsPage::demo_open`).
fn demo_colors(
    gfx: &Gfx,
    page: &mut ColorsPage,
    variant: &str,
    a: &mut crate::config::settings::AppearanceSettings,
) {
    use crate::ui::appearance::{presets, ColorKey};
    let words: Vec<&str> = variant.split('-').collect();
    let has = |w: &str| words.contains(&w);
    let dark = if has("dark") {
        true
    } else if has("light") {
        false
    } else {
        page.editing_dark()
    };
    page.set_editing_dark(dark);
    let preset = |key: &str| {
        presets(dark)
            .find(|p| p.key.ends_with(key))
            .map(|p| p.colors().to_table())
    };
    for (word, key) in [
        ("paper", "paper"),
        ("graphite", "graphite"),
        ("hc", "high_contrast"),
    ] {
        if has(word) {
            if let Some(t) = preset(key) {
                *a.colors_mut(dark) = t;
            }
        }
    }
    if has("custom") {
        let m = a.colors_mut(dark);
        let pairs: &[(ColorKey, &str)] = if dark {
            &[
                (ColorKey::Accent, "#F48FB1"),
                (ColorKey::AltRow, "#1F2023"),
                (ColorKey::Playing, "#FFB74D"),
            ]
        } else {
            &[
                (ColorKey::Accent, "#6A1B9A"),
                (ColorKey::AltRow, "#F6F4FA"),
                (ColorKey::Playing, "#AD1457"),
            ]
        };
        for (k, v) in pairs {
            m.insert(k.name().to_owned(), (*v).to_owned());
        }
    }
    if has("contrast") {
        let grey = if dark { "#5C5C5C" } else { "#9A9A9A" };
        a.colors_mut(dark).insert("text".into(), grey.into());
    }
    if has("fontset") {
        a.font_family = "Georgia".into();
        a.font_scale = 120;
        a.playlist_font_size = 11;
        a.mono_font_family = "Consolas".into();
    }
    if has("fonts") {
        page.set_families(crate::sys::fonts::system_families(gfx));
    }
}

/// Snapshot data of the ASIO variants (Faz 34): the demo devices and two demo
/// drivers (placeholders), the second chosen on its third and fourth outputs
/// and playing at 48 kHz with a 256-sample buffer.
fn demo_asio() -> (PrefsValues, AppInfo) {
    use crate::audio::asio::{Mode, Status};
    use crate::audio::{dsp::convert::SampleFormat, output::DeviceFormat};
    const DRIVERS: [&str; 2] = ["Generic Low Latency ASIO Driver", "USB Audio ASIO Driver"];
    let mut info = demo_info();
    let driver = crate::app::model::Model {
        device: Some(DeviceFormat {
            rate: 48_000,
            channels: 2,
            sample: SampleFormat::I32,
            exclusive: true,
        }),
        ..Default::default()
    };
    info.bit_perfect = driver.bit_perfect_text(false);
    info.asio = DRIVERS.iter().map(|d| d.to_string()).collect();
    info.asio_status = Some(Status {
        driver: DRIVERS[1].into(),
        buffer_frames: 256,
        rate: 48_000,
        input_latency: 288,
        output_latency: 320,
        sample_type: "Int32LSB",
        outputs: 8,
        first_channel: 2,
        channels: 2,
        mode: Mode::Pcm,
        running: true,
    });
    let mut v = demo_values();
    v.settings.output.device = crate::config::settings::OutputSettings::asio_device(DRIVERS[1]);
    v.settings.output.asio_channel_offset = 2;
    (v, info)
}

/// Snapshot `preferences:Formatting:error`: own patterns for the window
/// title and the tray, a status bar pattern with an unknown filter and a mini
/// player line with an unclosed `{if}` (their errors show under the boxes).
fn demo_format_errors(v: &mut PrefsValues) {
    let d = &mut v.settings.display;
    d.window_title = "%title% \u{00B7} %playback_time% \u{2014} Lorem".into();
    d.status_bar = "%codec% | {playback_time:shout}".into();
    d.tray_tooltip = String::new();
    d.mini_player_info = "{if album}%album%".into();
}

/// Snapshot values of the settings pages: the defaults, minimized to the
/// tray, the first demo device and a global lyrics folder.
fn demo_values() -> PrefsValues {
    let mut v = form::default_values();
    v.settings.general.minimize_to_tray = true;
    v.settings.lyrics.global_folder = "D:\\Lyrics".into();
    if let Some(d) = demo_info().devices.first() {
        v.settings.output.device = d.id.clone();
    }
    v
}

/// Snapshot data from the application: two devices (placeholders), shared
/// mode (the application's own text for it, in the interface language), file
/// types not registered.
fn demo_info() -> AppInfo {
    use crate::audio::output::{DeviceFormat, OutFormat};
    let shared = crate::app::model::Model {
        device: Some(DeviceFormat::shared(OutFormat {
            rate: 44_100,
            channels: 2,
            mask: 0,
        })),
        ..Default::default()
    };
    AppInfo {
        devices: vec![
            DeviceInfo {
                id: "{0.0.0.00000000}.{00000000-0000-0000-0000-000000000001}".into(),
                name: "Speakers (High Definition Audio Device)".into(),
            },
            DeviceInfo {
                id: "{0.0.0.00000000}.{00000000-0000-0000-0000-000000000002}".into(),
                name: "Headphones (USB Audio Device)".into(),
            },
        ],
        bit_perfect: shared.bit_perfect_text(false),
        file_types: Some(false),
        sample: Sample::default(),
        ..AppInfo::default()
    }
}

/// Snapshot state of the Keyboard Shortcuts page: Play / Pause and Stop as
/// global hotkeys, Play / Pause selected; `capture`: waiting for Next's new
/// chord with Ctrl+Alt held; `conflict`: Ctrl+O pressed for Random (in use by
/// File › Open), and Stop's hotkey refused by Windows.
fn demo_shortcuts(page: &mut ShortcutsPage, variant: &str) -> Result<(), String> {
    use super::prefs_shortcuts::row_of_id;
    let saved = crate::config::settings::Shortcuts {
        keys: Default::default(),
        global: vec![
            "Ctrl+Alt+P:playback.playpause".into(),
            "Ctrl+Alt+S:playback.stop".into(),
        ],
    };
    page.set(&saved);
    let select = |page: &mut ShortcutsPage, id: &str| {
        if let Some(r) = row_of_id(id) {
            page.select(r);
            page.scroll_to(r);
        }
    };
    const CTRL_ALT: Mods = Mods {
        ctrl: true,
        shift: false,
        alt: true,
    };
    match variant.to_ascii_lowercase().as_str() {
        "" => select(page, "playback.playpause"),
        "capture" => {
            select(page, "playback.next");
            page.start_capture();
            page.key_down(KeyItem::List, 0x11, CTRL_ALT, false);
            page.key_down(KeyItem::List, 0x12, CTRL_ALT, false);
        }
        "conflict" => {
            select(page, "playback.random");
            page.start_capture();
            page.key_down(
                KeyItem::List,
                u32::from(b'O'),
                Mods {
                    alt: false,
                    ..CTRL_ALT
                },
                false,
            );
            if let Some(stop) = Chord::parse("Ctrl+Alt+S") {
                page.set_failures(vec![(stop, crate::app::hotkeys::IN_USE.into())]);
            }
        }
        other => return Err(format!("unknown keyboard shortcuts state {other:?}")),
    }
    Ok(())
}

/// Snapshot values of the Integrations page: connected to Last.fm with a valid
/// ListenBrainz token (placeholders, no real account), or without a Last.fm
/// API key (`no_key`: the disabled group) and nothing set up.
fn demo_integrations(no_key: bool) -> (integ::Values, integ::Status) {
    if no_key {
        return (integ::Values::default(), integ::Status::default());
    }
    let values = integ::Values {
        lastfm_enabled: true,
        lb_enabled: true,
        lb_token: "00000000-0000-0000-0000-000000000000".into(),
        discord_enabled: false,
        discord_client_id: String::new(),
    };
    let status = integ::Status {
        has_key: true,
        lastfm: integ::LastFmStatus::Connected("example-user".into()),
        lb: integ::LbStatus::Valid("example-user".into()),
        lb_token: values.lb_token.clone(),
    };
    (values, status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::draw::W_REGULAR;

    #[test]
    fn pages_are_in_readme_order() {
        assert_eq!(PAGES[LIBRARY], "Library");
        assert_eq!(PAGES[INTEGRATIONS], "Integrations");
        assert_eq!(PAGES[SHORTCUTS], "Keyboard Shortcuts");
        assert_eq!(PAGES[PLUGINS], "Plugins");
        assert_eq!(PAGES[ALBUM_ART], "Album Art");
        assert_eq!(PAGES[ADVANCED], "Advanced");
        // Every page but Library, Integrations, Keyboard Shortcuts and
        // Plugins is a form.
        for (p, name) in PAGES.iter().enumerate() {
            let special = matches!(
                p,
                TOOLBAR | MENUS | LIBRARY | INTEGRATIONS | SHORTCUTS | PLUGINS | VST3 | COLORS
            );
            assert_eq!(form_rows(p).is_none(), special, "{name}");
        }
    }

    #[test]
    fn pages_are_found_by_name() {
        assert_eq!(page_index("General"), Some(GENERAL));
        assert_eq!(page_index("formatting"), Some(FORMATTING));
        assert_eq!(page_index("Toolbar"), Some(TOOLBAR));
        assert_eq!(page_index("menus"), Some(MENUS));
        assert_eq!(
            page_title(Lang::Tr, TOOLBAR),
            "Ara\u{00E7} \u{00E7}ubu\u{011F}u"
        );
        assert_eq!(page_title(Lang::Tr, MENUS), "Men\u{00FC}ler");
        assert_eq!(PAGES[FORMATTING], "Formatting");
        assert_eq!(page_title(Lang::Tr, FORMATTING), "Bi\u{00E7}imlendirme");
        assert_eq!(page_index("dsp"), Some(DSP));
        assert_eq!(page_index("colors-and-fonts"), Some(COLORS));
        assert_eq!(page_index("colors"), Some(COLORS));
        assert_eq!(
            page_title(Lang::Tr, COLORS),
            "Renkler ve yaz\u{0131} tipleri"
        );
        assert_eq!(page_indent(COLORS), SUBPAGE_INDENT);
        assert_eq!(page_index("album-art"), Some(ALBUM_ART));
        assert_eq!(page_index("Album Art"), Some(ALBUM_ART));
        assert_eq!(page_index(" Integrations "), Some(INTEGRATIONS));
        assert_eq!(page_index("keyboard-shortcuts"), Some(SHORTCUTS));
        assert_eq!(page_index("shortcuts"), Some(SHORTCUTS));
        assert_eq!(page_index("Plugins"), Some(PLUGINS));
        assert_eq!(page_index("plug-ins"), Some(PLUGINS));
        assert_eq!(page_index("Extensions"), None);
        assert_eq!(page_index(""), None);
    }

    #[test]
    fn demo_values_pick_a_listed_device() {
        let v = demo_values();
        let info = demo_info();
        assert_eq!(pages::device_index(&v, &info), 1);
        // The application's text for shared mode (unit tests run in English).
        assert_eq!(info.bit_perfect, "Bit-perfect: no (shared mode)");
        // Faz 34: the chosen demo driver is listed in its group, and loaded.
        let (v, info) = demo_asio();
        assert_eq!(pages::device_index(&v, &info), 5);
        assert!(pages::asio_buffer_text(Lang::En, &v, &info).starts_with("256 samples (5.3 ms)"));
        assert_eq!(info.bit_perfect, "Bit-perfect: no (nothing is playing)");
    }

    /// The page list shows the English names in English (the names the
    /// command line takes) and a translation of each in Turkish.
    #[test]
    fn page_titles_are_translated() {
        for (i, name) in PAGES.iter().enumerate() {
            assert_eq!(page_title(Lang::En, i), *name);
            let tr = page_title(Lang::Tr, i);
            assert!(!tr.is_empty() && !tr.starts_with("prefs."), "{name}");
        }
        assert_eq!(page_title(Lang::Tr, GENERAL), "Genel");
        assert_eq!(
            page_title(Lang::Tr, SHORTCUTS),
            "Klavye k\u{0131}sayollar\u{0131}"
        );
        assert_eq!(page_title(Lang::Tr, PLUGINS), "Eklentiler");
        assert_eq!(page_title(Lang::En, PAGES.len()), "");
    }

    /// Every page name fits the page list, and the Library page's buttons and
    /// texts fit the smallest window, in both languages (real UI font).
    #[test]
    fn page_list_and_library_fit_in_both_languages() {
        use crate::i18n::{format, text_in};
        let _com = crate::sys::com::ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        for lang in [Lang::En, Lang::Tr] {
            for s in [1.0f32, 1.25, 1.5, 2.0] {
                let m = |t: &str, w: u16| gfx.measure(t, font(s, w)).ceil() as i32;
                let size = (px(640, s), px(480, s));
                // Page list rows as painted: inside the frame, 6 px each side
                // (and the indent of Formatting).
                for i in 0..PAGES.len() {
                    let room = px(LIST_W, s) - 2 - px(6, s) - px(6 + page_indent(i), s);
                    let name = page_title(lang, i);
                    assert!(m(name, W_REGULAR) <= room, "{lang:?} at {s}: {name}");
                }
                let content = content_rect(size, s);
                let labels = [
                    "prefs.library.add",
                    "prefs.library.remove",
                    "prefs.library.rescan",
                ]
                .map(|k| text_in(lang, k));
                let gap = px(GAP, s);
                let total: i32 = labels
                    .iter()
                    .map(|l| controls::button_width(&gfx, l, s) + gap)
                    .sum();
                assert!(total - gap <= content.w, "{lang:?} at {s}");
                let watch = text_in(lang, "prefs.library.watch");
                let check = px(controls::CHECK_BOX, s) + px(6, s);
                assert!(check + m(watch, W_REGULAR) <= content.w, "{lang:?} at {s}");
                let stats = format(
                    text_in(lang, "prefs.library.stats"),
                    &[("tracks", &"123,456"), ("albums", &"12,345")],
                );
                assert!(m(&stats, W_REGULAR) <= content.w, "{lang:?} at {s}");
                let title = text_in(lang, "prefs.library.folders");
                assert!(m(title, W_SEMIBOLD) <= content.w, "{lang:?} at {s}");
                // Faz 41: the Toolbar and Menus pages.
                if let Err(e) = super::super::prefs_custom::fits(&gfx, lang, s, content) {
                    panic!("{e}");
                }
            }
        }
    }
}

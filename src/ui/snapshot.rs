//! Snapshot mode (§20.2): renders the main window (or a dialog, `--dialog`)
//! into a WIC bitmap and writes a PNG.

use super::frame::{self, Frame};
use super::hit::Hit;
use super::hittest::hit_test;
use super::paint::paint_main;
use super::state::UiState;
use super::theme::{SystemTheme, ThemeMode};
use crate::app::args::{MenuSpec, SnapshotOpts};
use crate::app::controller::{paint_menus, Controller, TIMER_MENU};
use crate::app::model::{Model, PlayStatus};
use crate::sys::d2d::{Gfx, PixelImage};
use crate::sys::window::{Mods, MouseButton};

/// Builds the model + UI state described by the options (shared with tests).
pub fn build_state(gfx: &Gfx, o: &SnapshotOpts) -> (Model, UiState) {
    let mut m = if o.fixture {
        Model::demo(o.state)
    } else {
        Model::new()
    };
    if !o.fixture {
        m.status = PlayStatus::Stopped;
    }
    let theme = match o.theme {
        ThemeMode::System => ThemeMode::Light,
        t => t,
    };
    let mut u = UiState::new(theme, SystemTheme::default());
    u.layout = o.layout;
    u.set_scale(o.scale);
    if let Some(spec) = o.custom {
        u.c.spec = spec;
    }
    if let Some(w) = o.side_w {
        u.a.side_w = w;
    }
    if let Some(h) = o.art_h {
        u.a.art_h = h;
        u.b.art_h = h;
    }
    if let Some(w) = o.lib_w {
        u.b.lib_w = w;
    }
    if let Some(w) = o.right_w {
        u.b.right_w = w;
    }
    if o.fixture {
        let view = o.tree_view.unwrap_or_default();
        u.tree = crate::app::fixture::demo_tree(&m.store, view);
    }
    if let Some(text) = &o.tree_filter {
        u.tree.set_filter(text);
        u.tree_search = text.clone();
    }
    if let Some(t) = o.tab {
        if t < m.playlists.len() {
            m.active = t;
        }
    }
    if let Some(p) = m.playlists.get_mut(m.active) {
        if let Some(sel) = &o.select {
            p.clear_selection();
            for &i in sel {
                p.set_selected(i, true);
            }
            if let Some(&first) = sel.first() {
                p.focus = Some(first);
                p.anchor = Some(first);
            }
        }
        if let Some(f) = o.focus {
            if f < p.len() {
                p.focus = Some(f);
            }
        }
    }
    if let Some(p) = o.pane {
        u.pane = p;
    }
    u.mnemonics = o.alt;
    if o.waveform {
        u.waveform = demo_waveform(&m);
    }
    if o.chapters {
        m.chapters = demo_chapters(&m);
    }
    if o.cd {
        demo_cd(&mut m, &mut u);
    }
    u.prepare(&m);
    let (w, h) = o.size;
    let mut f = compute_frame(gfx, &m, &u, w, h);
    if o.fixture && (f.grid.is_some() || f.album_grid().is_some()) {
        // Faz 35: the album grid shows the demo's albums.
        let (ix, _) = crate::app::controller::store_albums(&m);
        u.grid.set_albums(ix.list.clone(), None);
        u.grid.stale = false;
        f = compute_frame(gfx, &m, &u, w, h);
        fill_grid_covers(gfx, &mut u, &f);
    }
    u.art = art_image(gfx, &m, &f);
    fill_thumbs(gfx, &m, &mut u);
    if let (true, Some(r)) = (o.fixture, &f.c) {
        // Faz 32: the visualization panels show the synthetic signal.
        let shown = super::vis::Shown::of(r, u.scale);
        let ms = m.now.as_ref().map_or(0, |n| n.position_ms);
        super::vis::prime(&mut u.vis, &shown, m.status != PlayStatus::Stopped, ms);
    }
    if o.fixture {
        let view =
            f.b.as_ref()
                .map(|b| b.lyrics_text)
                .or_else(|| f.lyrics().map(|l| l.text));
        demo_lyrics(&m, &mut u, view);
    }
    (m, u)
}

/// `--cd` (Faz 39): drive `D:` holds the demo disc (a mock drive, named
/// from the canned MusicBrainz answer), whose second track plays in the
/// active "Audio CD" playlist.
pub fn demo_cd(m: &mut Model, u: &mut UiState) {
    use crate::app::model::NowPlaying;
    u.cd_drives = vec!['D'];
    let rip = crate::app::dialogs::rip::demo_model("setup");
    let Some(session) = &rip.session else {
        return;
    };
    let ids: Vec<u32> = session
        .toc
        .audio_tracks()
        .map(|t| m.store.upsert(rip.meta.track_info(session, t.number)))
        .collect();
    let mut p = crate::playlist::model::Playlist::new(crate::t!("playlist.audio_cd"));
    p.items = ids.clone();
    p.focus = Some(1);
    p.set_selected(1, true);
    m.playlists.push(p);
    m.active = m.playlists.len() - 1;
    if m.status != PlayStatus::Stopped {
        if let Some(info) = ids.get(1).and_then(|&id| m.store.get(id)).cloned() {
            m.now = Some(NowPlaying {
                playlist: Some(m.active),
                item: Some(1),
                track: ids[1],
                duration_ms: info.duration_ms,
                info,
                position_ms: 6_400,
                stream_title: None,
            });
        }
    }
}

/// Chapter marks for the playing demo track (`--chapters`, Faz 24): six
/// parts, one of them untitled.
pub fn demo_chapters(m: &Model) -> crate::app::model::Chapters {
    use crate::tags::chapters::Chapter;
    let Some(n) = m.now.as_ref() else {
        return Default::default();
    };
    let d = n.duration_ms.max(1);
    let parts = [
        (0, "Intro"),
        (12, "Harbour at Dawn"),
        (31, "The Long Pier"),
        (52, ""),
        (70, "Lights Out"),
        (88, "Coda"),
    ];
    crate::app::model::Chapters {
        track: n.track,
        list: parts
            .iter()
            .map(|&(pct, title)| Chapter {
                start_ms: d * pct / 100,
                title: title.to_string(),
            })
            .collect(),
    }
}

/// A waveform for the playing demo track (`--waveform`, Faz 25): a song's
/// shape — a quiet intro, verses, louder choruses, a fading end — with a
/// fixed pseudo-random ripple, so snapshots are stable.
pub fn demo_waveform(m: &Model) -> Option<std::sync::Arc<crate::audio::waveform::Waveform>> {
    use crate::audio::waveform::{level, Column, Waveform};
    let now = m.now.as_ref()?;
    let duration = now.duration_ms.max(1);
    const N: usize = 2048;
    let mut seed: u32 = 0x9E37_79B9;
    let columns = (0..N)
        .map(|i| {
            let x = i as f32 / N as f32;
            let section = match x {
                x if x < 0.06 => 0.18 + x * 6.0,
                x if x < 0.30 => 0.55,
                x if x < 0.42 => 0.85,
                x if x < 0.62 => 0.6,
                x if x < 0.80 => 0.9,
                x if x < 0.92 => 0.7,
                x => 0.7 * (1.0 - (x - 0.92) / 0.08),
            };
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let ripple = (seed >> 8) as f32 / (1u32 << 24) as f32;
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let ripple2 = (seed >> 8) as f32 / (1u32 << 24) as f32;
            let peak = (section * (0.7 + 0.3 * ripple)).clamp(0.0, 1.0);
            let rms = peak * (0.22 + 0.14 * ripple2);
            Column {
                peak: level(peak),
                rms: level(rms),
            }
        })
        .collect();
    Some(std::sync::Arc::new(Waveform::new(columns, duration)))
}

/// The demo's lyrics panel (§13.4): Ek B's `Harbour Lights.lrc` for the
/// playing track (at 1:23 the active line is "but the tide keeps finding me"),
/// `No lyrics for this track` for the others. `view`: the text area (scrolling).
pub fn demo_lyrics(m: &Model, u: &mut UiState, view: Option<crate::geom::Rect>) {
    use crate::lyrics::resolve::{Found, Outcome, Query, Source};
    let Some((id, t)) = art_track(m).and_then(|id| Some((id, m.track(id)?))) else {
        u.lyrics.start(0, String::new());
        return;
    };
    u.lyrics.start(id, Query::from_track(t).key());
    let outcome = match crate::app::fixture::demo_lyrics(t) {
        Some(text) => {
            let lyrics = crate::lyrics::lrc::parse(text);
            Outcome::Found(Found {
                source: Source::LrcFile,
                synced: lyrics.synced,
                lyrics,
                text: text.to_string(),
                path: None,
            })
        }
        None => Outcome::NotFound,
    };
    u.lyrics.show(&outcome, outcome.label(), 0);
    let playing = m
        .now
        .as_ref()
        .filter(|n| n.track == id && m.status != PlayStatus::Stopped);
    if let (Some(v), Some(n)) = (view, playing) {
        let scale = u.scale;
        u.lyrics.update(n.position_ms, 0, v.h, scale);
    }
}

/// Renders the 32×32 group covers of the active playlist (layout B) that are
/// not cached yet; the cache keeps the 64 most recently used.
pub fn fill_thumbs(gfx: &Gfx, m: &Model, u: &mut UiState) {
    if !u.detailed_rows() {
        return;
    }
    let Some(p) = m.active_playlist() else {
        return;
    };
    let Some(cache) = u.lists.get(m.active) else {
        return;
    };
    let keys: Vec<u64> = cache
        .groups
        .spans
        .iter()
        .filter_map(|s| p.items.get(s.first as usize))
        .filter_map(|id| m.track(*id))
        .map(|t| t.art_key)
        .filter(|&k| k != 0)
        .collect();
    let size = crate::geom::px(32, u.scale).max(1) as u32;
    for k in keys.into_iter().rev() {
        if u.touch_thumb(k) {
            continue;
        }
        if let Some(spec) = crate::app::fixture::cover_for(k) {
            if let Some(img) = super::art::render_cover(gfx, &spec, size, k ^ ((size as u64) << 48))
            {
                u.put_thumb(k, img);
            }
        }
    }
}

/// Draws the demo fixture's covers of the album grid's tiles in view and a
/// screen ahead (Faz 35) that are not drawn yet.
pub fn fill_grid_covers(gfx: &Gfx, u: &mut UiState, f: &Frame) {
    use super::widgets::albumgrid::{self as gw, Place};
    let shown: Vec<(Place, gw::GridRects)> = Place::ALL
        .iter()
        .filter_map(|p| {
            f.grid_area(*p)
                .map(|a| (*p, gw::layout(a, u.grid.size, u.scale)))
        })
        .collect();
    let order = gw::cover_order(&u.grid, &shown);
    let px = u.grid.size.cover_px(u.scale);
    let keep = order.len();
    for i in order {
        let Some(key) = u.grid.album(i).map(|a| a.key) else {
            continue;
        };
        if u.grid.covers.touch(key) {
            continue;
        }
        let spec = crate::app::fixture::cover_for(key);
        if let Some(img) =
            spec.and_then(|s| super::art::render_cover(gfx, &s, px, key ^ ((px as u64) << 40)))
        {
            u.grid.covers.put(key, img, gw::COVER_BYTES, keep);
        }
    }
    u.grid.covers.px = px;
}

/// Album art keys and first track ids of the cover group headers (layout B, the
/// custom layout's detailed rows) in view and one screen above and below it (the
/// thumbnails worth loading), nearest first.
pub fn visible_group_covers(m: &Model, u: &UiState, f: &Frame) -> Vec<(u64, u32)> {
    // View › Album grid covers the playlist (Faz 35).
    let list = u.detailed_rows() && f.grid.is_none();
    let Some(p) = m.active_playlist().filter(|_| list) else {
        return Vec::new();
    };
    let Some(cache) = u.lists.get(m.active) else {
        return Vec::new();
    };
    let scroll = p.scroll_y.max(0) as u64;
    let h = f.rows.h.max(0) as u64;
    let groups = &cache.groups;
    let mut out: Vec<(u64, u32, u64)> = groups
        .visible(scroll.saturating_sub(h), scroll + 2 * h)
        .into_iter()
        .filter_map(|vr| match vr.kind {
            crate::playlist::groups::RowAt::Header(g) => Some((g, vr.y)),
            _ => None,
        })
        .filter_map(|(g, y)| {
            let span = groups.spans.get(g)?;
            let id = *p.items.get(span.first as usize)?;
            let t = m.track(id)?;
            let dist = if y < scroll {
                scroll - y
            } else {
                y.saturating_sub(scroll + h)
            };
            (t.art_key != 0).then_some((t.art_key, id, dist))
        })
        .collect();
    out.sort_by_key(|&(_, _, d)| d);
    let mut seen = std::collections::HashSet::new();
    out.into_iter()
        .filter(|(k, _, _)| seen.insert(*k))
        .map(|(k, id, _)| (k, id))
        .collect()
}

pub fn compute_frame(gfx: &Gfx, m: &Model, u: &UiState, w: i32, h: i32) -> Frame {
    let s = u.scale;
    let measure = |t: &str, wt: u16| gfx.measure(t, super::draw::font(s, wt));
    frame::compute(m, u, w, h, &measure)
}

/// Cover for the art panel: the playing track while playing/paused, otherwise
/// the focused (or first selected) track of the active playlist.
pub fn art_track(m: &Model) -> Option<u32> {
    if m.status != PlayStatus::Stopped {
        if let Some(n) = &m.now {
            return Some(n.track);
        }
    }
    let p = m.active_playlist()?;
    let i = p.focus.or_else(|| p.first_selected())?;
    p.items.get(i).copied()
}

pub fn art_image(gfx: &Gfx, m: &Model, f: &Frame) -> Option<PixelImage> {
    let (_, image) = f.art()?;
    let id = art_track(m)?;
    let t = m.track(id)?;
    let spec = crate::app::fixture::cover_for(t.art_key)?;
    let size = image.w.max(1) as u32;
    super::art::render_cover(gfx, &spec, size, t.art_key ^ ((size as u64) << 48))
}

/// Renders with an open menu (`--menu`): the state goes through the same
/// [`Controller`] code the window uses; `--hover` then moves inside the menus.
fn render_with_menu(
    gfx: &Gfx,
    o: &SnapshotOpts,
    spec: &MenuSpec,
    m: Model,
    u: UiState,
) -> crate::sys::SysResult<crate::sys::d2d::BitmapTarget> {
    let (w, h) = o.size;
    let mut ctl = Controller::new(m, u);
    if o.plugins {
        ctl.set_plugins(crate::app::plugins::demo_config().command, false);
    }
    if o.quick_tags {
        ctl.set_quick_tags(&crate::app::quick_tags::demo());
    }
    if o.external_tags {
        ctl.external_loaded(crate::app::controller::demo_external(&ctl.m));
    }
    ctl.layout(gfx, w, h);
    ctl.take_effects();
    match spec {
        MenuSpec::MenuBar(name) => {
            let i = super::widgets::menubar::index(name)
                .or_else(|| name.trim().parse::<usize>().ok())
                .unwrap_or(0);
            ctl.open_menubar(gfx, i, o.alt);
        }
        MenuSpec::Combo(_) => ctl.open_combo(gfx, o.alt),
        MenuSpec::Context(x, y) => {
            ctl.mouse_down(gfx, MouseButton::Right, *x, *y, Mods::NONE, false);
            ctl.mouse_up(gfx, MouseButton::Right, *x, *y, Mods::NONE);
        }
    }
    if let Some((x, y)) = o.hover {
        ctl.mouse_move(gfx, x, y, Mods::NONE);
        // Snapshots do not wait for the submenu delay.
        if ctl
            .menu
            .as_ref()
            .is_some_and(|om| om.stack.pending.is_some())
        {
            ctl.timer(gfx, TIMER_MENU);
        }
    }
    render_controller(gfx, &mut ctl)
}

/// A controller in the state the options describe (for scripted snapshots).
pub fn controller(gfx: &Gfx, o: &SnapshotOpts) -> Controller {
    let (m, u) = build_state(gfx, o);
    let (w, h) = o.size;
    let mut ctl = Controller::new(m, u);
    ctl.layout(gfx, w, h);
    ctl.take_effects();
    ctl
}

/// Paints a controller's window (and open menus) into a bitmap.
pub fn render_controller(
    gfx: &Gfx,
    ctl: &mut Controller,
) -> crate::sys::SysResult<crate::sys::d2d::BitmapTarget> {
    let _ = ctl.take_effects();
    ctl.u.prepare(&ctl.m);
    ctl.u.art = art_image(gfx, &ctl.m, &ctl.f);
    fill_thumbs(gfx, &ctl.m, &mut ctl.u);
    fill_grid_covers(gfx, &mut ctl.u, &ctl.f);
    let (w, h) = (ctl.f.w, ctl.f.h);
    let target = gfx.bitmap_target(w.max(1) as u32, h.max(1) as u32)?;
    target.draw(gfx, |c| {
        paint_main(c, &ctl.m, &ctl.u, &ctl.f);
        paint_menus(c, ctl);
    })?;
    Ok(target)
}

/// Query shown by `--dialog library-search`.
pub const DEMO_QUERY: &str = "year GREATER 2018";

/// The demo playlist's tracks searched with `query` through the real library
/// database (in memory), as the Library search window would show them.
pub fn demo_search(
    m: &Model,
    query: &str,
) -> Result<Vec<crate::library::track::TrackInfo>, String> {
    use crate::library::db::Db;
    let tracks: Vec<crate::library::track::TrackInfo> = m
        .playlists
        .first()
        .map(|p| {
            p.items
                .iter()
                .filter_map(|&id| m.store.get(id).map(|t| (**t).clone()))
                .collect()
        })
        .unwrap_or_default();
    let mut db = Db::open_in_memory().map_err(|e| e.to_string())?;
    db.upsert_tracks(&tracks, true).map_err(|e| e.to_string())?;
    let compiled = crate::library::query::compile(query, 0).map_err(|e| e.to_string())?;
    Ok(db
        .search(&compiled, None)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|(_, t)| t)
        .collect())
}

/// Selected tracks of the active demo playlist (the focused one if none).
fn demo_selection(m: &Model) -> Vec<std::sync::Arc<crate::library::track::TrackInfo>> {
    let Some(p) = m.active_playlist() else {
        return Vec::new();
    };
    let mut rows = p.selected();
    if rows.is_empty() {
        rows.extend(p.focus);
    }
    rows.iter()
        .filter_map(|&i| p.items.get(i))
        .filter_map(|&id| m.store.get(id).cloned())
        .collect()
}

/// Pattern shown by `--dialog format-from-file-name` (fits the demo's file names).
pub const DEMO_PATTERN: &str = "%tracknumber% %title%";

/// Records shown by `--dialog lyrics-search`: an answer for Harbour Lights,
/// the exact match first (synced, Ek B lyrics), one without synced lyrics.
fn demo_lyrics_records() -> Vec<crate::lyrics::lrclib::LrclibRecord> {
    use crate::app::fixture::LYRICS_HARBOUR_LIGHTS;
    use crate::lyrics::lrclib::LrclibRecord;
    let plain = crate::lyrics::lrc::parse(LYRICS_HARBOUR_LIGHTS)
        .lines
        .into_iter()
        .map(|l| l.text)
        .collect::<Vec<_>>()
        .join("\n");
    let record = |id, title: &str, album: &str, duration, synced: Option<&str>| LrclibRecord {
        id,
        track_name: title.into(),
        artist_name: "Northern Static".into(),
        album_name: album.into(),
        duration,
        instrumental: false,
        plain_lyrics: Some(plain.clone()),
        synced_lyrics: synced.map(String::from),
    };
    // LRCLIB order; the dialog sorts them by distance from 4:56.
    vec![
        record(
            3,
            "Harbour Lights (Acoustic)",
            "Low Tide Radio (Deluxe Edition)",
            312.0,
            Some(LYRICS_HARBOUR_LIGHTS),
        ),
        record(
            1,
            "Harbour Lights",
            "Low Tide Radio",
            296.0,
            Some(LYRICS_HARBOUR_LIGHTS),
        ),
        record(2, "Harbour Lights", "Coastline Sessions", 297.0, None),
    ]
}

/// Equalizer demo: the user preset "Late night" (bass and treble up, mids and
/// preamp down) selected and enabled, a second user preset in the list.
fn demo_equalizer() -> (
    crate::app::dialogs::equalizer::EqState,
    Vec<crate::audio::dsp::eq::Preset>,
) {
    use crate::app::dialogs::equalizer::EqState;
    use crate::audio::dsp::eq::Preset;
    let late = Preset {
        name: "Late night".into(),
        preamp_db: -3.0,
        bands_db: [4.5, 3.5, 2.0, 0.5, -1.0, -1.5, 0.0, 1.5, 2.5, 3.0],
    };
    let podcast = Preset {
        name: "Podcast".into(),
        preamp_db: -1.0,
        bands_db: [-4.0, -3.0, -1.5, 0.0, 1.5, 3.0, 3.0, 2.0, 0.0, -2.0],
    };
    let state = EqState {
        enabled: true,
        preamp_db: late.preamp_db,
        bands_db: late.bands_db,
        preset: late.name.clone(),
    };
    (state, vec![late, podcast])
}

/// Radio browser snapshot: the selected station row (Northbound Jazz Lounge).
const DEMO_RADIO_SELECTED: usize = 2;

/// Equalizer snapshot: the slider with the keyboard focus (62 Hz) and the text
/// of the name box (`equalizer:save`).
const DEMO_EQ_FOCUS: usize = 2;
const DEMO_EQ_NAME: &str = "Late night 2";

/// `--dialog library-search | new-autoplaylist | custom-column | customize-layout |
/// convert[:opus|running|done] | organize[:rename|nofolder|running|done|undone] |
/// stats[:week|year|last-year|all|time|albums|tracks|genres|skipped|hover|empty|quiet|reading|min] |
/// bulk-tags[:errors|musicbrainz] | bpm-key[:running] |
/// replaygain[:albums|running|truepeak] | preferences[:Page[:variant]] |
/// properties[:Details|loudness] | properties-readonly | format-from-file-name |
/// lyrics-search | lyrics-editor | lyrics | mini-player[:width] | equalizer[:Save] |
/// parametric-eq[:profile|search] | dsp-manager[:convolver|error|restoration|vst3] |
/// restoration[:hum|off|manual] | vst3-params | speed |
/// add-location | radio | restore[:nolibrary] | about[:licenses]`: the dialog's
/// client area at its default size
/// (`lyrics`: layout A's Lyrics window; `mini-player`: the mini player, `:width`
/// in 96-DPI px; `equalizer:save`: with the Save preset… name box open;
/// `parametric-eq:profile`: a headphone profile just loaded,
/// `parametric-eq:search`: AutoEQ results, both from canned data;
/// `dsp-manager:convolver`: an impulse response loaded, `dsp-manager:error`: one
/// the convolver cannot use, `dsp-manager:restoration`: click and hum removal in
/// the chain; `dsp-manager:vst3`: fake VST3 plugins listed and in the chain;
/// `restoration`: the Vinyl restoration window (`:hum` the keyboard in its hum
/// section, `:off` both effects off, `:manual` 60 Hz and ten harmonics);
/// `vst3-params`: a plugin's generic parameter window; `radio`: Top
/// clicks with the demo stations; `preferences`:
/// General unless a page is named, e.g. `preferences:Playback`,
/// `preferences:album-art`, `preferences:keyboard-shortcuts:capture` or
/// `preferences:formatting:error`;
/// `about:licenses`: About's Third-party licenses window).
fn render_dialog(
    gfx: &Gfx,
    spec: &str,
    m: &Model,
    u: &UiState,
) -> crate::sys::SysResult<crate::sys::d2d::BitmapTarget> {
    use crate::app::dialogs::{prefs, search};
    use crate::sys::SysError;
    let (name, page) = spec.split_once(':').unwrap_or((spec, ""));
    match name.trim().to_ascii_lowercase().as_str() {
        // Layout A's Lyrics window (§7.7) at its default size.
        "lyrics" => {
            let mut panel = u.lyrics.clone();
            let view = crate::app::lyrics_window::default_view(u.scale);
            let playing = m
                .now
                .as_ref()
                .filter(|n| n.track == panel.track && m.status != PlayStatus::Stopped);
            if let Some(n) = playing {
                panel.update(n.position_ms, 0, view.h, u.scale);
            }
            crate::app::lyrics_window::snapshot(gfx, &u.t, u.scale, &panel)
        }
        // The mini player (Faz 24) with the art panel's cover.
        "mini-player" => crate::app::mini_player::snapshot(
            gfx,
            &u.t,
            u.scale,
            m,
            u.art.as_ref(),
            page.trim().parse().ok(),
        ),
        "library-search" => {
            let tracks = demo_search(m, DEMO_QUERY).map_err(SysError::msg)?;
            search::snapshot(
                gfx,
                &u.t,
                u.scale,
                DEMO_QUERY,
                tracks,
                u.columns(),
                &u.group_format,
            )
        }
        "new-autoplaylist" => crate::app::dialogs::autoplaylist::snapshot(
            gfx,
            &u.t,
            u.scale,
            "genre IS jazz AND rating GREATER",
            "year desc",
        ),
        // Faz 39: the Rip audio CD window and the release chooser.
        "rip" => crate::app::dialogs::rip::demo_snapshot(gfx, &u.t, u.scale, page),
        "cd-release" => crate::app::dialogs::cd_release::demo_snapshot(gfx, &u.t, u.scale),
        "convert" => {
            // The demo playlist's first twelve tracks (the window's selection).
            let tracks: Vec<crate::library::track::TrackInfo> = m
                .active_playlist()
                .map(|p| {
                    p.items
                        .iter()
                        .filter_map(|&id| m.store.get(id))
                        .take(12)
                        .map(|t| crate::library::track::TrackInfo::clone(t))
                        .collect()
                })
                .unwrap_or_default();
            crate::app::dialogs::convert::demo_snapshot(gfx, &u.t, u.scale, &tracks, page)
        }
        "organize" => {
            // The demo playlist's tracks (the window's selection).
            let tracks: Vec<crate::library::track::TrackInfo> = m
                .active_playlist()
                .map(|p| {
                    p.items
                        .iter()
                        .filter_map(|&id| m.store.get(id))
                        .take(19)
                        .map(|t| crate::library::track::TrackInfo::clone(t))
                        .collect()
                })
                .unwrap_or_default();
            crate::app::dialogs::organize::demo_snapshot(gfx, &u.t, u.scale, &tracks, page)
        }
        "bulk-tags" => {
            // The demo playlist's tracks (the window's selection).
            let tracks: Vec<crate::library::track::TrackInfo> = m
                .active_playlist()
                .map(|p| {
                    p.items
                        .iter()
                        .filter_map(|&id| m.store.get(id))
                        .take(19)
                        .map(|t| crate::library::track::TrackInfo::clone(t))
                        .collect()
                })
                .unwrap_or_default();
            crate::app::dialogs::bulk_tags::demo_snapshot(gfx, &u.t, u.scale, &tracks, page)
        }
        "bpm-key" | "replaygain" => {
            // The demo playlist's tracks (the window's selection), Faz 44 / 46.
            let tracks: Vec<crate::library::track::TrackInfo> = m
                .active_playlist()
                .map(|p| {
                    p.items
                        .iter()
                        .filter_map(|&id| m.store.get(id))
                        .take(14)
                        .map(|t| crate::library::track::TrackInfo::clone(t))
                        .collect()
                })
                .unwrap_or_default();
            let loudness = name.trim().eq_ignore_ascii_case("replaygain");
            crate::app::dialogs::analysis::demo_snapshot(
                gfx, &u.t, u.scale, &tracks, loudness, page,
            )
        }
        "health" => {
            // The whole demo library (the window reads every track).
            let tracks: Vec<crate::library::track::TrackInfo> = m
                .store
                .iter()
                .map(|t| crate::library::track::TrackInfo::clone(t))
                .collect();
            crate::app::dialogs::health::demo_snapshot(gfx, &u.t, u.scale, &tracks, page)
        }
        "stats" => {
            // The whole demo library, with made-up listening history (Faz 29).
            let tracks: Vec<crate::library::track::TrackInfo> = m
                .store
                .iter()
                .map(|t| crate::library::track::TrackInfo::clone(t))
                .collect();
            crate::app::dialogs::stats::demo_snapshot(gfx, &u.t, u.scale, &tracks, page)
        }
        "customize-layout" => crate::app::dialogs::layout::snapshot(
            gfx,
            &u.t,
            u.scale,
            crate::ui::layout_c::Spec::default(),
        ),
        "custom-column" => {
            let def = crate::playlist::columns::CustomColumnDef {
                id: 1,
                name: "Year \u{00B7} Disc".into(),
                template: "{date:year}{if totaldiscs > 1} \u{00B7} CD{discnumber}{end}".into(),
                align: crate::playlist::columns::ColumnAlign::Right,
            };
            let sample = m
                .now
                .as_ref()
                .map_or_else(crate::app::dialogs::prefs_pages::sample_track, |n| {
                    crate::library::track::TrackInfo::clone(&n.info)
                });
            crate::app::dialogs::column::snapshot(gfx, &u.t, u.scale, &def, &sample)
        }
        "preferences" => {
            let folders = vec![
                crate::library::db::Folder {
                    id: 1,
                    path: "C:\\Music".into(),
                    watch: true,
                },
                crate::library::db::Folder {
                    id: 2,
                    path: "D:\\Archive\\Lossless".into(),
                    watch: true,
                },
            ];
            prefs::snapshot(
                gfx,
                &u.t,
                u.scale,
                page.trim(),
                &folders,
                Some((150_000, 12_034)),
            )
            .map_err(SysError::msg)
        }
        "properties" | "properties-readonly" | "properties-external" => {
            let page = page.trim();
            // Faz 46: `loudness` is the Details tab with a ReplayGain scan's true
            // peak and loudness range.
            let loudness = page.eq_ignore_ascii_case("loudness");
            let tab = usize::from(page.eq_ignore_ascii_case("details") || loudness);
            let writable = name.trim().eq_ignore_ascii_case("properties");
            let mut tracks = demo_selection(m);
            if loudness {
                for (i, t) in tracks.iter_mut().enumerate() {
                    let t = std::sync::Arc::make_mut(t);
                    t.rg_track_gain = Some(-7.12 + i as f32 * 0.4);
                    t.rg_track_peak = Some(0.988);
                    t.rg_album_gain = Some(-7.84);
                    t.rg_album_peak = Some(0.998);
                    t.true_peak = Some(0.42 - i as f32 * 0.1);
                    t.lra = Some(6.4 + i as f32);
                    t.album_true_peak = Some(0.61);
                    t.album_lra = Some(7.9);
                }
            }
            crate::app::dialogs::properties::snapshot(
                gfx,
                &u.t,
                u.scale,
                tab,
                &tracks,
                writable,
                name.trim().eq_ignore_ascii_case("properties-external"),
            )
        }
        "format-from-file-name" => {
            let paths: Vec<String> = m
                .playlists
                .first()
                .map(|p| {
                    p.items
                        .iter()
                        .take(14)
                        .filter_map(|&id| m.store.get(id).map(|t| t.path.clone()))
                        .collect()
                })
                .unwrap_or_default();
            crate::app::dialogs::format::snapshot(gfx, &u.t, u.scale, &paths, DEMO_PATTERN)
        }
        "lyrics-search" => {
            use crate::app::dialogs::lyrics_search::{self, SearchInit};
            let init = SearchInit {
                artist: "Northern Static".into(),
                title: "Harbour Lights".into(),
                album: "Low Tide Radio".into(),
                duration_ms: 296_000,
            };
            lyrics_search::snapshot(gfx, &u.t, u.scale, &init, demo_lyrics_records(), Some(0))
        }
        "lyrics-editor" => crate::app::dialogs::lyrics_editor::snapshot(
            gfx,
            &u.t,
            u.scale,
            crate::app::fixture::LYRICS_HARBOUR_LIGHTS,
        ),
        "equalizer" => {
            let naming = match page.trim().to_ascii_lowercase().as_str() {
                "" => None,
                "save" => Some(DEMO_EQ_NAME),
                other => return Err(SysError::msg(format!("unknown equalizer page {other:?}"))),
            };
            let (state, user) = demo_equalizer();
            crate::app::dialogs::equalizer::snapshot(
                gfx,
                &u.t,
                u.scale,
                &state,
                &user,
                Some(DEMO_EQ_FOCUS),
                naming,
            )
        }
        "parametric-eq" => {
            let page = page.trim().to_ascii_lowercase();
            if !matches!(page.as_str(), "" | "profile" | "search") {
                return Err(SysError::msg(format!(
                    "unknown parametric-eq page {page:?}"
                )));
            }
            crate::app::dialogs::peq::demo_snapshot(gfx, &u.t, u.scale, &page)
        }
        "dsp-manager" => {
            use crate::app::dialogs::dsp_manager::{self, Demo};
            let page = page.trim().to_ascii_lowercase();
            if !matches!(
                page.as_str(),
                "" | "convolver" | "error" | "restoration" | "vst3"
            ) {
                return Err(SysError::msg(format!("unknown dsp-manager page {page:?}")));
            }
            let demo = Demo::parse((!page.is_empty()).then_some(page.as_str()));
            dsp_manager::snapshot(gfx, &u.t, u.scale, demo)
        }
        "restoration" => {
            use crate::app::dialogs::restoration::{self, Demo};
            let page = page.trim().to_ascii_lowercase();
            if !matches!(page.as_str(), "" | "hum" | "off" | "manual") {
                return Err(SysError::msg(format!("unknown restoration page {page:?}")));
            }
            let demo = Demo::parse((!page.is_empty()).then_some(page.as_str()));
            restoration::snapshot(gfx, &u.t, u.scale, demo)
        }
        "vst3-params" => crate::app::dialogs::vst3_params::snapshot(gfx, &u.t, u.scale),
        "speed" => crate::app::dialogs::speed::snapshot(gfx, &u.t, u.scale, 125),
        "add-location" => crate::app::dialogs::location::snapshot(
            gfx,
            &u.t,
            u.scale,
            "http://radio.example:8000/night-ferry.pls",
        ),
        "restore" => crate::app::dialogs::restore::snapshot(
            gfx,
            &u.t,
            u.scale,
            !page.trim().eq_ignore_ascii_case("nolibrary"),
        ),
        "radio" => crate::app::dialogs::radio::snapshot(
            gfx,
            &u.t,
            u.scale,
            crate::app::fixture::demo_stations(),
            &crate::app::fixture::DEMO_RADIO_FAVORITES,
            Some(DEMO_RADIO_SELECTED),
        ),
        "about" => {
            use crate::app::dialogs::about;
            match page.trim().to_ascii_lowercase().as_str() {
                "" => about::snapshot(gfx, &u.t, u.scale),
                "licenses" => about::snapshot_licenses(gfx, &u.t, u.scale),
                other => Err(SysError::msg(format!("unknown about page {other:?}"))),
            }
        }
        other => Err(SysError::msg(format!("unknown dialog {other:?}"))),
    }
}

pub fn render(gfx: &Gfx, o: &SnapshotOpts) -> crate::sys::SysResult<crate::sys::d2d::BitmapTarget> {
    let (m, mut u) = build_state(gfx, o);
    if let Some(spec) = &o.dialog {
        return render_dialog(gfx, spec, &m, &u);
    }
    if let Some(spec) = &o.menu {
        return render_with_menu(gfx, o, spec, m, u);
    }
    let (w, h) = o.size;
    let f = compute_frame(gfx, &m, &u, w, h);
    if let Some((x, y)) = o.hover {
        u.hover = hit_test(&m, &u, &f, x, y);
    }
    if let Some((x, y)) = o.press {
        let hit = hit_test(&m, &u, &f, x, y);
        u.pressed = hit;
        u.hover = hit;
        if hit == Hit::ScrollThumb {
            u.scroll_drag = true;
        }
    }
    let target = gfx.bitmap_target(w.max(1) as u32, h.max(1) as u32)?;
    target.draw(gfx, |c| paint_main(c, &m, &u, &f))?;
    Ok(target)
}

/// Entry point of `--snapshot`; returns the process exit code.
pub fn run(o: &SnapshotOpts) -> i32 {
    // `--lang tr` (§20.4 Turkish snapshots); English otherwise. Process-wide, so it
    // is set here and not in `render` (tests render in parallel threads).
    crate::i18n::set_lang(
        match o.lang.as_deref().map(str::to_ascii_lowercase).as_deref() {
            Some("tr") => crate::i18n::Lang::Tr,
            _ => crate::i18n::Lang::En,
        },
    );
    let _com = crate::sys::com::ComGuard::mta();
    let gfx = match Gfx::new() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("snapshot: graphics init failed: {e}");
            return 2;
        }
    };
    match render(&gfx, o).and_then(|t| t.save_png(&gfx, &o.out)) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("snapshot: {e}");
            1
        }
    }
}

/// (file name, snapshot arguments). Coordinates are client-area pixels at 1280×769.
pub const MATRIX: &[(&str, &str)] = &[
    // Layout × theme × state.
    (
        "a-light-playing",
        "--layout a --theme light --state playing",
    ),
    ("a-light-paused", "--layout a --theme light --state paused"),
    (
        "a-light-stopped",
        "--layout a --theme light --state stopped",
    ),
    ("a-dark-playing", "--layout a --theme dark --state playing"),
    (
        "a-light-waveform",
        "--layout a --theme light --state playing --waveform",
    ),
    (
        "a-dark-waveform",
        "--layout a --theme dark --state playing --waveform",
    ),
    (
        "a-dark-waveform-hover",
        "--layout a --theme dark --state playing --waveform --hover 600,44",
    ),
    (
        "b-dark-waveform",
        "--layout b --theme dark --state playing --waveform",
    ),
    (
        "a-light-waveform-scale-1.5",
        "--layout a --theme light --state playing --waveform --scale 1.5",
    ),
    (
        "a-light-chapters",
        "--layout a --theme light --state playing --chapters",
    ),
    (
        "a-dark-chapters-waveform",
        "--layout a --theme dark --state playing --chapters --waveform",
    ),
    (
        "a-light-menu-chapters",
        "--layout a --theme light --state playing --chapters --menu menubar:Playback --hover 160,290",
    ),
    (
        "a-dark-menu-chapters-tr",
        "--layout a --theme dark --state playing --chapters --lang tr --menu menubar:Playback --hover 300,290",
    ),
    (
        "a-dark-menu-sleep",
        "--layout a --theme dark --state playing --menu menubar:Playback --hover 160,268",
    ),
    (
        "a-light-menu-smart",
        "--layout a --theme light --state playing --menu menubar:Library --hover 240,195",
    ),
    (
        "a-dark-menu-tagging",
        "--layout a --theme dark --state playing --select 3,4 --menu menubar:Library --hover 240,246",
    ),
    (
        "a-light-menu-radio",
        "--layout a --theme light --state playing --menu menubar:Playback --hover 160,195",
    ),
    (
        "a-dark-combo-order-tr",
        "--layout a --theme dark --lang tr --menu combo:order",
    ),
    (
        "a-dark-context-radio-tr",
        "--layout a --theme dark --lang tr --menu context@700,224 --hover 760,282",
    ),
    ("a-dark-paused", "--layout a --theme dark --state paused"),
    ("a-dark-stopped", "--layout a --theme dark --state stopped"),
    // Empty playlist (tab 3 = New Playlist).
    (
        "a-light-empty",
        "--layout a --theme light --state stopped --tab 3",
    ),
    (
        "a-dark-empty",
        "--layout a --theme dark --state stopped --tab 3",
    ),
    // Row states.
    (
        "a-light-row-hover",
        "--layout a --theme light --hover 700,224",
    ),
    (
        "a-dark-row-hover",
        "--layout a --theme dark --hover 700,224",
    ),
    (
        "a-light-multi-select",
        "--layout a --theme light --select 2,4-6 --focus 6",
    ),
    (
        "a-dark-multi-select",
        "--layout a --theme dark --select 2,4-6 --focus 6",
    ),
    (
        "a-light-focus-unselected",
        "--layout a --theme light --select 2 --focus 4",
    ),
    (
        "a-dark-focus-unselected",
        "--layout a --theme dark --select 2 --focus 4",
    ),
    (
        "a-light-list-inactive",
        "--layout a --theme light --select 0,2 --pane side",
    ),
    (
        "a-dark-list-inactive",
        "--layout a --theme dark --select 0,2 --pane side",
    ),
    // Toolbar buttons.
    (
        "a-light-btn-hover",
        "--layout a --theme light --hover 41,34",
    ),
    (
        "a-light-btn-press",
        "--layout a --theme light --press 41,34",
    ),
    ("a-dark-btn-hover", "--layout a --theme dark --hover 41,34"),
    ("a-dark-btn-press", "--layout a --theme dark --press 41,34"),
    (
        "a-light-combo-hover",
        "--layout a --theme light --hover 230,34",
    ),
    (
        "a-light-seek-hover",
        "--layout a --theme light --hover 545,34",
    ),
    (
        "a-light-menubar-hover",
        "--layout a --theme light --hover 50,10",
    ),
    (
        "a-light-tab-hover",
        "--layout a --theme light --hover 365,67",
    ),
    (
        "a-light-header-hover",
        "--layout a --theme light --hover 500,88",
    ),
    // Splitter limits and minimum window.
    (
        "a-light-side-200",
        "--layout a --theme light --side-width 200",
    ),
    (
        "a-light-side-400",
        "--layout a --theme light --side-width 400",
    ),
    ("a-light-800x469", "--layout a --theme light --size 800x469"),
    ("a-dark-800x469", "--layout a --theme dark --size 800x469"),
    // Scales.
    (
        "a-light-playing-125",
        "--layout a --theme light --scale 1.25 --size 1600x961",
    ),
    (
        "a-light-playing-150",
        "--layout a --theme light --scale 1.5 --size 1920x1154",
    ),
    (
        "a-light-playing-200",
        "--layout a --theme light --scale 2.0 --size 2560x1538",
    ),
    // Keyboard mode of the menu bar.
    ("a-light-mnemonics", "--layout a --theme light --alt"),
    // Phase 3: open menus (§20.4 "sağ tık menüsü açık, menü çubuğu File açık,
    // order combo açık").
    (
        "a-light-menu-file",
        "--layout a --theme light --menu menubar:File",
    ),
    (
        "a-dark-menu-file",
        "--layout a --theme dark --menu menubar:File",
    ),
    (
        "a-light-menu-file-hover",
        "--layout a --theme light --menu menubar:File --hover 60,56",
    ),
    (
        "a-dark-menu-file-hover",
        "--layout a --theme dark --menu menubar:File --hover 60,56",
    ),
    (
        "a-light-menu-order",
        "--layout a --theme light --menu menubar:Playback --hover 160,173",
    ),
    (
        "a-dark-menu-order",
        "--layout a --theme dark --menu menubar:Playback --hover 160,173",
    ),
    (
        "a-light-menu-edit-kbd",
        "--layout a --theme light --menu menubar:Edit --alt",
    ),
    (
        "a-dark-menu-view-kbd",
        "--layout a --theme dark --menu menubar:View --alt",
    ),
    (
        "a-light-context",
        "--layout a --theme light --menu context@700,224",
    ),
    (
        "a-dark-context",
        "--layout a --theme dark --menu context@700,224",
    ),
    (
        "a-light-context-rating",
        "--layout a --theme light --menu context@700,224 --hover 760,377",
    ),
    (
        "a-dark-context-rating",
        "--layout a --theme dark --menu context@700,224 --hover 760,377",
    ),
    (
        "a-light-context-tab",
        "--layout a --theme light --menu context@365,67",
    ),
    (
        "a-light-context-header",
        "--layout a --theme light --menu context@500,88",
    ),
    (
        "a-light-context-art",
        "--layout a --theme light --menu context@120,150",
    ),
    (
        "a-light-combo",
        "--layout a --theme light --menu combo:order",
    ),
    ("a-dark-combo", "--layout a --theme dark --menu combo:order"),
    (
        "a-light-combo-menu-hover",
        "--layout a --theme light --menu combo:order --hover 230,81",
    ),
    (
        "a-light-menu-800x469",
        "--layout a --theme light --size 800x469 --menu context@700,400",
    ),
    // Dialogs (§7.7).
    // Layout B (§20.4).
    (
        "b-light-playing",
        "--layout b --theme light --state playing",
    ),
    ("b-light-paused", "--layout b --theme light --state paused"),
    (
        "b-light-stopped",
        "--layout b --theme light --state stopped",
    ),
    ("b-dark-playing", "--layout b --theme dark --state playing"),
    (
        "c-light-playing",
        "--layout c --theme light --state playing",
    ),
    ("c-dark-playing", "--layout c --theme dark --state playing"),
    ("c-dark-stopped", "--layout c --theme dark --state stopped"),
    (
        "c-light-menu-view-layout",
        "--layout c --theme light --menu menubar:View --hover 150,34",
    ),
    ("c-light-800x469", "--layout c --theme light --size 800x469"),
    // Faz 32b: bases of the filter panel scripts (Turkish; an empty playlist).
    (
        "c-light-tr",
        "--layout c --theme light --state playing --lang tr",
    ),
    (
        "c-light-empty",
        "--layout c --theme light --state stopped --tab 3",
    ),
    (
        "c-dark-scale-1.5",
        "--layout c --theme dark --state playing --scale 1.5 --size 1920x1154",
    ),
    ("b-dark-paused", "--layout b --theme dark --state paused"),
    ("b-dark-stopped", "--layout b --theme dark --state stopped"),
    (
        "b-light-empty",
        "--layout b --theme light --state stopped --tab 3",
    ),
    (
        "b-dark-empty",
        "--layout b --theme dark --state stopped --tab 3",
    ),
    (
        "b-light-row-hover",
        "--layout b --theme light --hover 700,224",
    ),
    (
        "b-dark-row-hover",
        "--layout b --theme dark --hover 700,224",
    ),
    (
        "b-light-multi-select",
        "--layout b --theme light --select 2,4-6 --focus 6",
    ),
    (
        "b-dark-multi-select",
        "--layout b --theme dark --select 2,4-6 --focus 6",
    ),
    (
        "b-light-focus-unselected",
        "--layout b --theme light --select 2 --focus 4",
    ),
    (
        "b-dark-focus-unselected",
        "--layout b --theme dark --select 2 --focus 4",
    ),
    ("b-light-tree-focus", "--layout b --theme light --pane tree"),
    ("b-dark-tree-focus", "--layout b --theme dark --pane tree"),
    (
        "b-light-tree-hover",
        "--layout b --theme light --hover 100,132",
    ),
    (
        "b-dark-tree-hover",
        "--layout b --theme dark --hover 100,132",
    ),
    (
        "b-light-tree-filter",
        "--layout b --theme light --pane tree --tree-filter glass",
    ),
    (
        "b-dark-tree-no-matches",
        "--layout b --theme dark --pane tree --tree-filter zzz",
    ),
    (
        "b-light-tree-genre",
        "--layout b --theme light --tree-view genre_artist_album",
    ),
    (
        "b-dark-tree-year",
        "--layout b --theme dark --tree-view year_album",
    ),
    (
        "b-light-tree-folder",
        "--layout b --theme light --tree-view folder",
    ),
    (
        "b-light-btn-hover",
        "--layout b --theme light --hover 41,34",
    ),
    ("b-dark-btn-press", "--layout b --theme dark --press 41,34"),
    (
        "b-dark-btn-disabled",
        "--layout b --theme dark --state stopped --tab 3 --hover 41,34",
    ),
    (
        "b-light-tab-hover",
        "--layout b --theme light --hover 345,62",
    ),
    ("b-dark-tab-hover", "--layout b --theme dark --hover 345,62"),
    (
        "b-light-header-hover",
        "--layout b --theme light --hover 450,84",
    ),
    (
        "b-light-lib-180",
        "--layout b --theme light --lib-width 180",
    ),
    (
        "b-light-lib-400",
        "--layout b --theme light --lib-width 400",
    ),
    (
        "b-dark-right-480",
        "--layout b --theme dark --right-width 480",
    ),
    (
        "b-dark-right-220",
        "--layout b --theme dark --right-width 220",
    ),
    ("b-light-800x469", "--layout b --theme light --size 800x469"),
    ("b-dark-800x469", "--layout b --theme dark --size 800x469"),
    (
        "b-dark-playing-125",
        "--layout b --theme dark --scale 1.25 --size 1600x961",
    ),
    (
        "b-dark-playing-150",
        "--layout b --theme dark --scale 1.5 --size 1920x1154",
    ),
    (
        "b-dark-playing-200",
        "--layout b --theme dark --scale 2.0 --size 2560x1538",
    ),
    (
        "b-light-menu-file",
        "--layout b --theme light --menu menubar:File",
    ),
    (
        "b-dark-menu-file",
        "--layout b --theme dark --menu menubar:File",
    ),
    (
        "b-dark-menu-view",
        "--layout b --theme dark --menu menubar:View --hover 110,32",
    ),
    (
        "b-light-menu-order",
        "--layout b --theme light --menu combo:order",
    ),
    (
        "b-dark-menu-order",
        "--layout b --theme dark --menu combo:order",
    ),
    (
        "b-light-context",
        "--layout b --theme light --menu context@700,224",
    ),
    (
        "b-dark-context",
        "--layout b --theme dark --menu context@700,224",
    ),
    (
        "b-light-context-tree",
        "--layout b --theme light --menu context@100,192",
    ),
    (
        "b-dark-context-tree",
        "--layout b --theme dark --menu context@100,192",
    ),
    (
        "b-light-context-search",
        "--layout b --theme light --menu context@100,67",
    ),
    (
        "b-dark-context-tab",
        "--layout b --theme dark --menu context@340,62",
    ),
    (
        "b-dark-menu-800x469",
        "--layout b --theme dark --size 800x469 --menu context@500,300",
    ),
    (
        "dialog-library-search-light",
        "--theme light --dialog library-search",
    ),
    (
        "dialog-library-search-dark",
        "--theme dark --dialog library-search",
    ),
    (
        "dialog-library-search-150",
        "--theme light --scale 1.5 --dialog library-search",
    ),
    (
        "dialog-new-autoplaylist-light",
        "--theme light --dialog new-autoplaylist",
    ),
    (
        "dialog-new-autoplaylist-dark",
        "--theme dark --dialog new-autoplaylist",
    ),
    (
        "dialog-custom-column-light",
        "--theme light --dialog custom-column",
    ),
    (
        "dialog-custom-column-dark",
        "--theme dark --dialog custom-column",
    ),
    (
        "dialog-customize-layout-light",
        "--theme light --dialog customize-layout",
    ),
    (
        "dialog-customize-layout-dark",
        "--theme dark --dialog customize-layout",
    ),
    // Faz 44: BPM and key analysis results, the Tagging menu, the Display page's
    // notation and the BPM / Key columns (script `faz44-columns-*`).
    ("faz44-bpm-key-light", "--theme light --dialog bpm-key"),
    (
        "faz44-base-tr-dark",
        "--layout a --theme dark --lang tr --state playing",
    ),
    (
        "faz44-base-scale-1.5-light",
        "--layout a --theme light --state playing --scale 1.5 --size 1920x1154",
    ),
    ("faz44-bpm-key-dark", "--theme dark --dialog bpm-key"),
    (
        "faz44-bpm-key-running-light",
        "--theme light --dialog bpm-key:running",
    ),
    (
        "faz44-bpm-key-running-tr-dark",
        "--theme dark --lang tr --dialog bpm-key:running",
    ),
    ("faz44-bpm-key-tr-light", "--theme light --lang tr --dialog bpm-key"),
    (
        "faz44-bpm-key-scale-1.5-dark",
        "--theme dark --scale 1.5 --dialog bpm-key",
    ),
    (
        "faz44-menu-tagging-light",
        "--layout a --theme light --state playing --select 3,4 --menu menubar:Library --hover 240,246",
    ),
    (
        "faz44-menu-tagging-tr-dark",
        "--layout a --theme dark --lang tr --state playing --select 3,4 --menu menubar:Library --hover 240,246",
    ),
    (
        "faz44-preferences-display-light",
        "--theme light --dialog preferences:Display",
    ),
    (
        "faz44-preferences-display-tr-dark",
        "--theme dark --lang tr --dialog preferences:Display",
    ),
    // Faz 46: the ReplayGain results (true peak, loudness range), the Properties
    // dialog's loudness rows and the columns (script `faz46-columns-*`).
    ("faz46-replaygain-light", "--theme light --dialog replaygain"),
    ("faz46-replaygain-dark", "--theme dark --dialog replaygain"),
    (
        "faz46-replaygain-albums-light",
        "--theme light --dialog replaygain:albums",
    ),
    (
        "faz46-replaygain-albums-tr-dark",
        "--theme dark --lang tr --dialog replaygain:albums",
    ),
    (
        "faz46-replaygain-running-light",
        "--theme light --dialog replaygain:running",
    ),
    (
        "faz46-replaygain-truepeak-tr-light",
        "--theme light --lang tr --dialog replaygain:truepeak",
    ),
    (
        "faz46-replaygain-scale-1.5-dark",
        "--theme dark --scale 1.5 --dialog replaygain:albums",
    ),
    (
        "faz46-properties-loudness-light",
        "--theme light --select 2,5-7 --dialog properties:loudness",
    ),
    (
        "faz46-properties-loudness-tr-dark",
        "--theme dark --lang tr --dialog properties:loudness",
    ),
    (
        "faz46-properties-loudness-scale-1.5-light",
        "--theme light --scale 1.5 --dialog properties:loudness",
    ),
    ("dialog-health-light", "--theme light --dialog health"),
    ("dialog-health-dark", "--theme dark --dialog health"),
    (
        "dialog-health-unchecked-light",
        "--theme light --dialog health:unchecked",
    ),
    (
        "dialog-health-broken-dark",
        "--theme dark --dialog health:broken",
    ),
    (
        "dialog-health-transcoded-light",
        "--theme light --dialog health:transcoded",
    ),
    (
        "dialog-health-dr-dark",
        "--theme dark --dialog health:dynamicrange",
    ),
    (
        "dialog-health-tags-light",
        "--theme light --dialog health:albumtags",
    ),
    (
        "dialog-health-checking-dark",
        "--theme dark --dialog health:checking",
    ),
    (
        "dialog-health-tr-light",
        "--theme light --lang tr --dialog health:missingtags",
    ),
    (
        "dialog-health-scale-1.5",
        "--theme light --scale 1.5 --dialog health:gaps",
    ),
    ("dialog-convert-light", "--theme light --dialog convert"),
    ("dialog-convert-dark", "--theme dark --dialog convert"),
    (
        "dialog-convert-opus-light",
        "--theme light --dialog convert:opus",
    ),
    (
        "dialog-convert-running-light",
        "--theme light --dialog convert:running",
    ),
    (
        "dialog-convert-running-dark",
        "--theme dark --dialog convert:running",
    ),
    (
        "dialog-convert-done-light",
        "--theme light --dialog convert:done",
    ),
    (
        "dialog-convert-done-dark",
        "--theme dark --dialog convert:done",
    ),
    (
        "dialog-convert-tr-light",
        "--theme light --lang tr --dialog convert",
    ),
    (
        "dialog-convert-done-tr-dark",
        "--theme dark --lang tr --dialog convert:done",
    ),
    (
        "dialog-convert-scale-1.5",
        "--theme light --scale 1.5 --dialog convert:opus",
    ),
    ("dialog-organize-light", "--theme light --dialog organize"),
    ("dialog-organize-dark", "--theme dark --dialog organize"),
    (
        "dialog-organize-rename-light",
        "--theme light --dialog organize:rename",
    ),
    (
        "dialog-organize-nofolder-dark",
        "--theme dark --dialog organize:nofolder",
    ),
    (
        "dialog-organize-running-light",
        "--theme light --dialog organize:running",
    ),
    (
        "dialog-organize-done-dark",
        "--theme dark --dialog organize:done",
    ),
    (
        "dialog-organize-undone-light",
        "--theme light --dialog organize:undone",
    ),
    (
        "dialog-organize-tr-light",
        "--theme light --lang tr --dialog organize",
    ),
    (
        "dialog-organize-scale-1.5",
        "--theme light --scale 1.5 --dialog organize",
    ),
    ("dialog-stats-light", "--theme light --dialog stats"),
    ("dialog-stats-dark", "--theme dark --dialog stats:hover"),
    (
        "dialog-stats-week-light",
        "--theme light --dialog stats:week+skipped",
    ),
    (
        "dialog-stats-year-dark",
        "--theme dark --dialog stats:year+albums+time",
    ),
    (
        "dialog-stats-last-year-light",
        "--theme light --dialog stats:last-year+genres",
    ),
    (
        "dialog-stats-all-time-light",
        "--theme light --dialog stats:all+tracks+hover",
    ),
    ("dialog-stats-empty-light", "--theme light --dialog stats:empty"),
    ("dialog-stats-quiet-dark", "--theme dark --dialog stats:quiet"),
    (
        "dialog-stats-reading-light",
        "--theme light --dialog stats:reading",
    ),
    ("dialog-stats-tr-light", "--theme light --lang tr --dialog stats"),
    (
        "dialog-stats-tr-dark",
        "--theme dark --lang tr --dialog stats:year+time+hover",
    ),
    (
        "dialog-stats-min-tr-light",
        "--theme light --lang tr --dialog stats:min+week+skipped",
    ),
    (
        "dialog-stats-scale-1.5",
        "--theme light --scale 1.5 --dialog stats",
    ),
    ("dialog-bulk-tags-light", "--theme light --dialog bulk-tags"),
    ("dialog-bulk-tags-dark", "--theme dark --dialog bulk-tags"),
    (
        "dialog-bulk-tags-errors-light",
        "--theme light --dialog bulk-tags:errors",
    ),
    (
        "dialog-bulk-tags-musicbrainz-dark",
        "--theme dark --dialog bulk-tags:musicbrainz",
    ),
    (
        "dialog-bulk-tags-musicbrainz-tr-light",
        "--theme light --lang tr --dialog bulk-tags:musicbrainz",
    ),
    (
        "dialog-bulk-tags-tr-light",
        "--theme light --lang tr --dialog bulk-tags",
    ),
    (
        "dialog-bulk-tags-scale-1.5",
        "--theme light --scale 1.5 --dialog bulk-tags",
    ),
    (
        "dialog-preferences-library-light",
        "--theme light --dialog preferences:Library",
    ),
    (
        "dialog-preferences-library-dark",
        "--theme dark --dialog preferences:Library",
    ),
    (
        "dialog-preferences-integrations-light",
        "--theme light --dialog preferences:Integrations",
    ),
    (
        "dialog-preferences-integrations-dark",
        "--theme dark --dialog preferences:Integrations",
    ),
    (
        "dialog-preferences-integrations-nokey-light",
        "--theme light --dialog preferences:Integrations:nokey",
    ),
    (
        "dialog-preferences-integrations-150",
        "--theme dark --scale 1.5 --dialog preferences:Integrations",
    ),
    (
        "dialog-preferences-general-light",
        "--theme light --dialog preferences:General",
    ),
    (
        "dialog-preferences-general-dark",
        "--theme dark --dialog preferences:General",
    ),
    (
        "dialog-preferences-display-light",
        "--theme light --dialog preferences:Display",
    ),
    (
        "dialog-preferences-display-dark",
        "--theme dark --dialog preferences:Display",
    ),
    // Faz 36: Display › Formatting, with broken patterns (`:error`).
    (
        "dialog-preferences-formatting-light",
        "--theme light --dialog preferences:Formatting",
    ),
    (
        "dialog-preferences-formatting-error-light",
        "--theme light --dialog preferences:Formatting:error",
    ),
    (
        "dialog-preferences-formatting-error-dark",
        "--theme dark --dialog preferences:Formatting:error",
    ),
    (
        "dialog-preferences-formatting-error-tr-light",
        "--theme light --lang tr --dialog preferences:Formatting:error",
    ),
    (
        "dialog-preferences-formatting-error-150",
        "--theme dark --scale 1.5 --dialog preferences:Formatting:error",
    ),
    (
        "dialog-preferences-playback-light",
        "--theme light --dialog preferences:Playback",
    ),
    (
        "dialog-preferences-playback-dark",
        "--theme dark --dialog preferences:Playback",
    ),
    (
        "dialog-preferences-output-light",
        "--theme light --dialog preferences:Output",
    ),
    (
        "dialog-preferences-output-dark",
        "--theme dark --dialog preferences:Output",
    ),
    // Faz 34: demo ASIO drivers, one chosen and playing; the device list open.
    (
        "dialog-preferences-output-asio-light",
        "--theme light --dialog preferences:Output:asio",
    ),
    (
        "dialog-preferences-output-asio-dark",
        "--theme dark --dialog preferences:Output:asio",
    ),
    (
        "dialog-preferences-output-asio-tr",
        "--theme light --lang tr --dialog preferences:Output:asio",
    ),
    (
        "dialog-preferences-output-asio-list-light",
        "--theme light --dialog preferences:Output:asio-list",
    ),
    (
        "dialog-preferences-output-asio-list-dark",
        "--theme dark --dialog preferences:Output:asio-list",
    ),
    (
        "dialog-preferences-dsp-light",
        "--theme light --dialog preferences:DSP",
    ),
    (
        "dialog-preferences-dsp-dark",
        "--theme dark --dialog preferences:DSP",
    ),
    (
        "dialog-preferences-lyrics-light",
        "--theme light --dialog preferences:Lyrics",
    ),
    (
        "dialog-preferences-lyrics-dark",
        "--theme dark --dialog preferences:Lyrics",
    ),
    (
        "dialog-preferences-album-art-light",
        "--theme light --dialog preferences:album-art",
    ),
    (
        "dialog-preferences-album-art-dark",
        "--theme dark --dialog preferences:album-art",
    ),
    (
        "dialog-preferences-radio-light",
        "--theme light --dialog preferences:Radio",
    ),
    (
        "dialog-preferences-radio-dark",
        "--theme dark --dialog preferences:Radio",
    ),
    (
        "dialog-preferences-advanced-light",
        "--theme light --dialog preferences:Advanced",
    ),
    (
        "dialog-preferences-advanced-dark",
        "--theme dark --dialog preferences:Advanced",
    ),
    // Faz 37: Back up… and Restore… beside Open data folder.
    (
        "dialog-preferences-advanced-tr-light",
        "--theme light --lang tr --dialog preferences:Advanced",
    ),
    (
        "dialog-preferences-general-150",
        "--theme light --scale 1.5 --dialog preferences:General",
    ),
    (
        "dialog-properties-light",
        "--theme light --dialog properties",
    ),
    ("dialog-properties-dark", "--theme dark --dialog properties"),
    (
        "dialog-properties-multi-light",
        "--theme light --select 2,5-7 --dialog properties",
    ),
    (
        "dialog-properties-details-dark",
        "--theme dark --select 2,5-7 --dialog properties:Details",
    ),
    (
        "dialog-properties-readonly-light",
        "--theme light --dialog properties-readonly",
    ),
    (
        "dialog-properties-150",
        "--theme light --scale 1.5 --dialog properties",
    ),
    (
        "dialog-format-from-file-name-light",
        "--theme light --dialog format-from-file-name",
    ),
    (
        "dialog-format-from-file-name-dark",
        "--theme dark --dialog format-from-file-name",
    ),
    // Faz 10: lyrics windows.
    (
        "dialog-lyrics-search-light",
        "--theme light --dialog lyrics-search",
    ),
    (
        "dialog-lyrics-search-dark",
        "--theme dark --dialog lyrics-search",
    ),
    (
        "dialog-lyrics-search-150",
        "--theme light --scale 1.5 --dialog lyrics-search",
    ),
    (
        "dialog-lyrics-editor-light",
        "--theme light --dialog lyrics-editor",
    ),
    (
        "dialog-lyrics-editor-dark",
        "--theme dark --dialog lyrics-editor",
    ),
    (
        "dialog-lyrics-window-light",
        "--theme light --dialog lyrics",
    ),
    ("dialog-lyrics-window-dark", "--theme dark --dialog lyrics"),
    // Faz 24: the mini player.
    ("mini-player-light", "--theme light --dialog mini-player"),
    ("mini-player-dark", "--theme dark --dialog mini-player"),
    (
        "mini-player-paused-dark",
        "--theme dark --state paused --dialog mini-player",
    ),
    (
        "mini-player-stopped-light",
        "--theme light --state stopped --dialog mini-player",
    ),
    (
        "mini-player-tr-light",
        "--theme light --lang tr --state stopped --dialog mini-player",
    ),
    (
        "mini-player-scale-1.5",
        "--theme light --scale 1.5 --dialog mini-player",
    ),
    // Faz 11: equalizer.
    ("dialog-equalizer-light", "--theme light --dialog equalizer"),
    ("dialog-equalizer-dark", "--theme dark --dialog equalizer"),
    (
        "dialog-equalizer-150",
        "--theme light --scale 1.5 --dialog equalizer",
    ),
    // Faz 26: parametric EQ, AutoEQ headphone profiles and crossfeed.
    (
        "dialog-parametric-eq-light",
        "--theme light --dialog parametric-eq",
    ),
    (
        "dialog-parametric-eq-dark",
        "--theme dark --dialog parametric-eq",
    ),
    (
        "dialog-parametric-eq-profile-dark",
        "--theme dark --dialog parametric-eq:profile",
    ),
    (
        "dialog-parametric-eq-search-light",
        "--theme light --dialog parametric-eq:search",
    ),
    (
        "dialog-parametric-eq-tr-light",
        "--theme light --lang tr --dialog parametric-eq:profile",
    ),
    (
        "dialog-parametric-eq-scale-1.5",
        "--theme light --scale 1.5 --dialog parametric-eq:search",
    ),
    // Faz 33: the DSP chain and the convolver (Playback › DSP Manager…).
    ("dialog-dsp-manager-light", "--theme light --dialog dsp-manager"),
    ("dialog-dsp-manager-dark", "--theme dark --dialog dsp-manager"),
    (
        "dialog-dsp-manager-tr-light",
        "--theme light --lang tr --dialog dsp-manager:convolver",
    ),
    (
        "dialog-dsp-manager-scale-1.5",
        "--theme light --scale 1.5 --dialog dsp-manager:convolver",
    ),
    (
        "dialog-dsp-manager-convolver-light",
        "--theme light --dialog dsp-manager:convolver",
    ),
    (
        "dialog-dsp-manager-convolver-dark",
        "--theme dark --dialog dsp-manager:convolver",
    ),
    (
        "dialog-dsp-manager-error-light",
        "--theme light --dialog dsp-manager:error",
    ),
    (
        "dialog-dsp-manager-error-tr-dark",
        "--theme dark --lang tr --dialog dsp-manager:error",
    ),
    (
        "a-light-menu-playback-dsp-manager",
        "--layout a --theme light --state playing --menu menubar:Playback --hover 160,407",
    ),
    (
        "a-dark-menu-playback-dsp-manager-tr",
        "--layout a --theme dark --state playing --lang tr --menu menubar:Playback --hover 260,407",
    ),
    // Faz 48: vinyl restoration (click and hum removal in the DSP chain).
    (
        "dialog-dsp-manager-restoration-light",
        "--theme light --dialog dsp-manager:restoration",
    ),
    (
        "dialog-dsp-manager-restoration-dark",
        "--theme dark --dialog dsp-manager:restoration",
    ),
    (
        "dialog-dsp-manager-restoration-tr-light",
        "--theme light --lang tr --dialog dsp-manager:restoration",
    ),
    (
        "dialog-dsp-manager-restoration-scale-1.5",
        "--theme light --scale 1.5 --dialog dsp-manager:restoration",
    ),
    ("dialog-restoration-light", "--theme light --dialog restoration"),
    ("dialog-restoration-dark", "--theme dark --dialog restoration"),
    (
        "dialog-restoration-tr-light",
        "--theme light --lang tr --dialog restoration",
    ),
    (
        "dialog-restoration-hum-tr-dark",
        "--theme dark --lang tr --dialog restoration:hum",
    ),
    (
        "dialog-restoration-scale-1.5",
        "--theme light --scale 1.5 --dialog restoration:manual",
    ),
    (
        "dialog-restoration-off-light",
        "--theme light --dialog restoration:off",
    ),
    (
        "dialog-restoration-off-dark",
        "--theme dark --dialog restoration:off",
    ),
    (
        "dialog-restoration-manual-dark",
        "--theme dark --dialog restoration:manual",
    ),
    // Faz 38: VST3 plugins (fake data): in the DSP Manager, the generic
    // parameter window and Preferences › DSP › VST3 with a blacklisted plugin.
    (
        "dialog-dsp-manager-vst3-light",
        "--theme light --dialog dsp-manager:vst3",
    ),
    (
        "dialog-dsp-manager-vst3-dark",
        "--theme dark --dialog dsp-manager:vst3",
    ),
    (
        "dialog-dsp-manager-vst3-tr-light",
        "--theme light --lang tr --dialog dsp-manager:vst3",
    ),
    (
        "dialog-dsp-manager-vst3-scale-1.5",
        "--theme dark --scale 1.5 --dialog dsp-manager:vst3",
    ),
    ("dialog-vst3-params-light", "--theme light --dialog vst3-params"),
    ("dialog-vst3-params-dark", "--theme dark --dialog vst3-params"),
    (
        "dialog-vst3-params-tr-light",
        "--theme light --lang tr --dialog vst3-params",
    ),
    (
        "dialog-vst3-params-scale-1.5",
        "--theme light --scale 1.5 --dialog vst3-params",
    ),
    (
        "dialog-preferences-vst3-light",
        "--theme light --dialog preferences:VST3",
    ),
    (
        "dialog-preferences-vst3-dark",
        "--theme dark --dialog preferences:VST3",
    ),
    (
        "dialog-preferences-vst3-tr-light",
        "--theme light --lang tr --dialog preferences:VST3",
    ),
    (
        "dialog-preferences-vst3-scale-1.5",
        "--theme dark --scale 1.5 --dialog preferences:VST3",
    ),
    // Faz 11: playback speed (Speed › Custom…).
    ("dialog-speed-light", "--theme light --dialog speed"),
    ("dialog-speed-dark", "--theme dark --dialog speed"),
    (
        "dialog-speed-150",
        "--theme light --scale 1.5 --dialog speed",
    ),
    // Faz 12: File › Add location….
    (
        "dialog-add-location-light",
        "--theme light --dialog add-location",
    ),
    (
        "dialog-add-location-dark",
        "--theme dark --dialog add-location",
    ),
    // Faz 37: File › Restore….
    ("dialog-restore-light", "--theme light --dialog restore"),
    ("dialog-restore-dark", "--theme dark --dialog restore"),
    (
        "dialog-restore-tr-light",
        "--theme light --lang tr --dialog restore",
    ),
    (
        "dialog-restore-nolibrary-150",
        "--theme dark --scale 1.5 --dialog restore:nolibrary",
    ),
    // Faz 39: audio CDs (a mock drive with the demo disc).
    ("dialog-rip-light", "--theme light --dialog rip"),
    ("dialog-rip-dark", "--theme dark --dialog rip"),
    ("dialog-rip-tr-light", "--theme light --lang tr --dialog rip"),
    ("dialog-rip-150", "--theme dark --scale 1.5 --dialog rip"),
    ("dialog-rip-reading-light", "--theme light --dialog rip:reading"),
    ("dialog-rip-failed-dark", "--theme dark --dialog rip:failed"),
    ("dialog-rip-blank-light", "--theme light --dialog rip:blank"),
    ("dialog-rip-running-light", "--theme light --dialog rip:running"),
    ("dialog-rip-running-dark", "--theme dark --dialog rip:running"),
    ("dialog-rip-done-dark", "--theme dark --dialog rip:done"),
    (
        "dialog-rip-done-tr-light",
        "--theme light --lang tr --dialog rip:done",
    ),
    ("dialog-rip-errors-light", "--theme light --dialog rip:errors"),
    (
        "dialog-rip-errors-tr-dark",
        "--theme dark --lang tr --dialog rip:errors",
    ),
    (
        "dialog-rip-errors-150",
        "--theme light --scale 1.5 --dialog rip:errors",
    ),
    ("dialog-cd-release-light", "--theme light --dialog cd-release"),
    ("dialog-cd-release-dark", "--theme dark --dialog cd-release"),
    (
        "dialog-cd-release-tr-150",
        "--theme light --lang tr --scale 1.5 --dialog cd-release",
    ),
    (
        "a-light-cd-playlist",
        "--layout a --theme light --state playing --cd",
    ),
    (
        "b-dark-cd-playlist",
        "--layout b --theme dark --state playing --cd",
    ),
    (
        "a-light-menu-playback-cd",
        "--layout a --theme light --state playing --cd --menu menubar:Playback",
    ),
    (
        "a-dark-menu-library-cd-tr",
        "--layout a --theme dark --lang tr --cd --menu menubar:Library",
    ),
    (
        "a-light-menu-playback-nocd",
        "--layout a --theme light --state playing --menu menubar:Playback",
    ),
    // Faz 12: radio browser.
    ("dialog-radio-light", "--theme light --dialog radio"),
    ("dialog-radio-dark", "--theme dark --dialog radio"),
    (
        "dialog-radio-150",
        "--theme light --scale 1.5 --dialog radio",
    ),
    // Faz 15: Preferences › Keyboard Shortcuts.
    (
        "dialog-preferences-shortcuts-light",
        "--theme light --dialog preferences:keyboard-shortcuts",
    ),
    (
        "dialog-preferences-shortcuts-dark",
        "--theme dark --dialog preferences:keyboard-shortcuts",
    ),
    (
        "dialog-preferences-shortcuts-capture-light",
        "--theme light --dialog preferences:keyboard-shortcuts:capture",
    ),
    (
        "dialog-preferences-shortcuts-capture-dark",
        "--theme dark --dialog preferences:keyboard-shortcuts:capture",
    ),
    (
        "dialog-preferences-shortcuts-conflict-light",
        "--theme light --dialog preferences:keyboard-shortcuts:conflict",
    ),
    (
        "dialog-preferences-shortcuts-conflict-dark",
        "--theme dark --dialog preferences:keyboard-shortcuts:conflict",
    ),
    (
        "dialog-preferences-shortcuts-150",
        "--theme light --scale 1.5 --dialog preferences:keyboard-shortcuts",
    ),
    // Faz 15: Help › About Lorem.
    ("dialog-about-light", "--theme light --dialog about"),
    ("dialog-about-dark", "--theme dark --dialog about"),
    (
        "dialog-about-150",
        "--theme dark --scale 1.5 --dialog about",
    ),
    (
        "dialog-about-licenses-light",
        "--theme light --dialog about:licenses",
    ),
    (
        "dialog-about-licenses-dark",
        "--theme dark --dialog about:licenses",
    ),
    // Faz 30: Preferences › Plugins and custom commands in the menus.
    (
        "dialog-preferences-plugins-light",
        "--theme light --dialog preferences:plugins",
    ),
    (
        "dialog-preferences-plugins-dark",
        "--theme dark --dialog preferences:plugins",
    ),
    (
        "dialog-preferences-plugins-tr-light",
        "--theme light --lang tr --dialog preferences:plugins",
    ),
    (
        "dialog-preferences-plugins-150",
        "--theme dark --scale 1.5 --dialog preferences:plugins",
    ),
    (
        "a-light-context-plugins",
        "--layout a --theme light --plugins --menu context@700,224",
    ),
    (
        "a-dark-context-plugins-tr",
        "--layout a --theme dark --lang tr --plugins --menu context@700,224",
    ),
    (
        "a-light-menu-plugins-playback",
        "--layout a --theme light --state playing --plugins --menu menubar:Playback",
    ),
    (
        "b-light-context-tree-plugins",
        "--layout b --theme light --plugins --menu context@100,192",
    ),
    // Faz 32: the visualization panels of the custom layout.
    (
        "c-light-vis-all",
        "--layout c --theme light --state playing --custom spectrum,peak_meter,spectrogram,oscilloscope",
    ),
    (
        "c-dark-vis-all",
        "--layout c --theme dark --state playing --custom spectrum,peak_meter,spectrogram,oscilloscope",
    ),
    (
        "c-light-vis-paused",
        "--layout c --theme light --state paused --custom spectrum,peak_meter,spectrogram,oscilloscope",
    ),
    (
        "c-dark-vis-stopped",
        "--layout c --theme dark --state stopped --custom spectrum,peak_meter,spectrogram,oscilloscope",
    ),
    (
        "c-light-vis-tr",
        "--layout c --theme light --lang tr --state playing --custom library,peak_meter,art,spectrum",
    ),
    (
        "c-dark-vis-tr-stopped",
        "--layout c --theme dark --lang tr --state stopped --custom spectrum,peak_meter,spectrogram,oscilloscope",
    ),
    (
        "c-dark-vis-scale-1.5",
        "--layout c --theme dark --state playing --scale 1.5 --size 1920x1154 --custom spectrum,peak_meter,spectrogram,oscilloscope",
    ),
    (
        "c-light-vis-scale-1.5",
        "--layout c --theme light --state playing --scale 1.5 --size 1920x1154 --custom oscilloscope,spectrogram,peak_meter,spectrum",
    ),
    (
        "c-light-vis-small",
        "--layout c --theme light --state playing --size 800x340 --custom spectrum,peak_meter,spectrogram,oscilloscope",
    ),
    (
        "c-dark-vis-small",
        "--layout c --theme dark --state playing --size 800x340 --custom oscilloscope,spectrogram,peak_meter,spectrum",
    ),
    (
        "c-light-vis-alone",
        "--layout c --theme light --state playing --custom -,spectrum,-,spectrogram",
    ),
    (
        "c-light-vis-menu-spectrum",
        "--layout c --theme light --state playing --custom spectrum,peak_meter,spectrogram,oscilloscope --menu context@120,200",
    ),
    (
        "c-dark-vis-menu-scope-tr",
        "--layout c --theme dark --lang tr --state playing --custom spectrum,peak_meter,spectrogram,oscilloscope --menu context@1130,500",
    ),
    // Faz 43: bases of the playback extras scripts (A-B loop, stop modes,
    // intro scan) in Turkish and at 1.5, and the Playback page with its rows.
    (
        "a-light-extras-tr",
        "--layout a --theme light --state playing --lang tr",
    ),
    (
        "a-dark-extras-tr",
        "--layout a --theme dark --state playing --lang tr",
    ),
    (
        "a-light-extras-scale-1.5",
        "--layout a --theme light --state playing --scale 1.5",
    ),
    (
        "dialog-preferences-playback-extras-tr",
        "--theme light --lang tr --dialog preferences:Playback",
    ),
    (
        "dialog-preferences-playback-extras-150",
        "--theme dark --scale 1.5 --dialog preferences:Playback",
    ),
    // Faz 45: quick tag presets — Preferences › Tagging, Edit › Quick tags
    // (none defined, then the demo presets) and the row and tree menus.
    (
        "dialog-preferences-tagging-light",
        "--theme light --dialog preferences:tagging",
    ),
    (
        "dialog-preferences-tagging-dark",
        "--theme dark --dialog preferences:tagging:second",
    ),
    (
        "dialog-preferences-tagging-tr-light",
        "--theme light --lang tr --dialog preferences:tagging",
    ),
    (
        "dialog-preferences-tagging-150",
        "--theme dark --scale 1.5 --dialog preferences:tagging",
    ),
    (
        "dialog-preferences-tagging-empty",
        "--theme light --dialog preferences:tagging:empty",
    ),
    (
        "a-light-menu-edit-quick-empty",
        "--layout a --theme light --menu menubar:Edit --hover 150,326",
    ),
    (
        "a-light-menu-edit-quick",
        "--layout a --theme light --quick-tags --menu menubar:Edit --hover 150,326",
    ),
    (
        "a-dark-menu-edit-quick-tr",
        "--layout a --theme dark --lang tr --quick-tags --menu menubar:Edit --hover 150,326",
    ),
    (
        "a-light-context-quick",
        "--layout a --theme light --quick-tags --menu context@700,224 --hover 760,443",
    ),
    (
        "a-dark-context-quick-tr",
        "--layout a --theme dark --lang tr --quick-tags --menu context@700,224 --hover 760,443",
    ),
    (
        "b-light-context-tree-quick",
        "--layout b --theme light --quick-tags --menu context@100,192 --hover 160,301",
    ),
    (
        "a-light-context-quick-150",
        "--layout a --theme light --scale 1.5 --quick-tags --menu context@700,224 --hover 780,553",
    ),
    // Faz 47: external tags — Properties of files that cannot be tagged,
    // Library › Tagging with tags stored in the library.
    (
        "dialog-properties-external-light",
        "--theme light --dialog properties-external",
    ),
    (
        "dialog-properties-external-dark",
        "--theme dark --select 2,5-7 --dialog properties-external",
    ),
    (
        "dialog-properties-external-tr-light",
        "--theme light --lang tr --dialog properties-external",
    ),
    (
        "dialog-properties-external-150",
        "--theme light --scale 1.5 --select 2,5-7 --dialog properties-external",
    ),
    (
        "a-dark-menu-tagging-external",
        "--layout a --theme dark --state playing --external-tags --select 0 --menu menubar:Library --hover 240,246",
    ),
    (
        "a-light-menu-tagging-external-tr",
        "--layout a --theme light --lang tr --state playing --external-tags --select 0 --menu menubar:Library --hover 240,246",
    ),
    // Faz 41: Preferences › Display › Toolbar and › Menus (customized; the
    // `default` variant as installed); View with Toolbar and Customize
    // toolbar… (scripts `faz41-*`: the customized toolbars and menus).
    (
        "faz41-preferences-toolbar-light",
        "--theme light --dialog preferences:Toolbar",
    ),
    (
        "faz41-preferences-toolbar-dark",
        "--theme dark --dialog preferences:Toolbar",
    ),
    (
        "faz41-preferences-toolbar-tr-light",
        "--theme light --lang tr --dialog preferences:Toolbar",
    ),
    (
        "faz41-preferences-toolbar-150",
        "--theme dark --scale 1.5 --dialog preferences:Toolbar",
    ),
    (
        "faz41-preferences-toolbar-default-light",
        "--theme light --dialog preferences:Toolbar:default",
    ),
    (
        "faz41-preferences-menus-light",
        "--theme light --dialog preferences:Menus",
    ),
    (
        "faz41-preferences-menus-dark",
        "--theme dark --dialog preferences:Menus",
    ),
    (
        "faz41-preferences-menus-tr-dark",
        "--theme dark --lang tr --dialog preferences:Menus",
    ),
    (
        "faz41-preferences-menus-row-light",
        "--theme light --dialog preferences:Menus:row",
    ),
    (
        "faz41-preferences-menus-150",
        "--theme light --scale 1.5 --dialog preferences:Menus",
    ),
    (
        "faz41-menu-view-light",
        "--layout a --theme light --state playing --menu menubar:View --hover 120,129",
    ),
    (
        "faz41-menu-view-tr-dark",
        "--layout a --theme dark --lang tr --state playing --menu menubar:View --hover 150,129",
    ),
    // Faz 42: Display › Colors and Fonts (the main window with schemes and
    // fonts: `cargo xtask snapshots`' SCHEMES).
    (
        "faz42-prefs-colors-light",
        "--theme light --dialog preferences:colors-and-fonts",
    ),
    (
        "faz42-prefs-colors-dark",
        "--theme dark --dialog preferences:colors-and-fonts",
    ),
    (
        "faz42-prefs-colors-tr-light",
        "--theme light --lang tr --dialog preferences:colors-and-fonts",
    ),
    (
        "faz42-prefs-colors-tr-dark",
        "--theme dark --lang tr --dialog preferences:colors-and-fonts:custom",
    ),
    (
        "faz42-prefs-colors-150",
        "--theme light --scale 1.5 --dialog preferences:colors-and-fonts:custom",
    ),
    (
        "faz42-prefs-colors-150-dark-picker",
        "--theme dark --scale 1.5 --dialog preferences:colors-and-fonts:picker",
    ),
    (
        "faz42-prefs-colors-light-custom",
        "--theme light --dialog preferences:colors-and-fonts:custom",
    ),
    (
        "faz42-prefs-colors-dark-custom",
        "--theme dark --dialog preferences:colors-and-fonts:custom",
    ),
    (
        "faz42-prefs-colors-light-editing-dark",
        "--theme light --dialog preferences:colors-and-fonts:dark-graphite",
    ),
    (
        "faz42-prefs-colors-light-picker",
        "--theme light --dialog preferences:colors-and-fonts:custom-picker",
    ),
    (
        "faz42-prefs-colors-dark-picker",
        "--theme dark --dialog preferences:colors-and-fonts:picker",
    ),
    (
        "faz42-prefs-colors-tr-picker",
        "--theme light --lang tr --dialog preferences:colors-and-fonts:picker",
    ),
    (
        "faz42-prefs-colors-light-fonts",
        "--theme light --dialog preferences:colors-and-fonts:fonts",
    ),
    (
        "faz42-prefs-colors-dark-fonts",
        "--theme dark --dialog preferences:colors-and-fonts:fontset-fonts",
    ),
    (
        "faz42-prefs-colors-light-scheme-list",
        "--theme light --dialog preferences:colors-and-fonts:scheme",
    ),
    (
        "faz42-prefs-colors-light-fontset",
        "--theme light --dialog preferences:colors-and-fonts:fontset",
    ),
    (
        "faz42-prefs-colors-light-hc",
        "--theme light --dialog preferences:colors-and-fonts:hc",
    ),
    (
        "faz42-prefs-colors-dark-hc",
        "--theme dark --dialog preferences:colors-and-fonts:hc",
    ),
    (
        "faz42-prefs-colors-light-paper",
        "--theme light --dialog preferences:colors-and-fonts:paper",
    ),
    (
        "faz42-prefs-colors-light-contrast",
        "--theme light --dialog preferences:colors-and-fonts:contrast",
    ),
    (
        "faz42-prefs-colors-dark-contrast-tr",
        "--theme dark --lang tr --dialog preferences:colors-and-fonts:contrast",
    ),
    (
        "faz42-prefs-display-tree",
        "--theme light --dialog preferences:formatting",
    ),
    // Faz 49: the smaller first window and the menu icons.
    (
        "faz49-window-a-light",
        "--layout a --theme light --state playing --size 1000x600",
    ),
    (
        "faz49-window-a-dark-175",
        "--layout a --theme dark --state playing --scale 1.75 --size 1750x1050",
    ),
    (
        "faz49-window-b-dark",
        "--layout b --theme dark --state playing --size 1000x600",
    ),
    (
        "faz49-window-c-light-tr",
        "--layout c --theme light --lang tr --state playing --size 1000x600",
    ),
    (
        "faz49-menu-file-light",
        "--layout a --theme light --size 1000x600 --menu menubar:File --hover 60,56",
    ),
    (
        "faz49-menu-file-dark-tr",
        "--layout a --theme dark --lang tr --size 1000x600 --menu menubar:File",
    ),
    (
        "faz49-menu-edit-light",
        "--layout a --theme light --state playing --size 1000x600 --menu menubar:Edit",
    ),
    (
        "faz49-menu-view-dark",
        "--layout a --theme dark --state playing --size 1000x600 --menu menubar:View --hover 120,34",
    ),
    (
        "faz49-menu-playback-light",
        "--layout a --theme light --state playing --size 1000x600 --menu menubar:Playback --hover 160,173",
    ),
    (
        "faz49-menu-playback-dark-tr",
        "--layout a --theme dark --lang tr --state playing --size 1000x600 --menu menubar:Playback",
    ),
    (
        "faz49-menu-library-light",
        "--layout a --theme light --state playing --size 1000x600 --menu menubar:Library",
    ),
    (
        "faz49-menu-help-dark",
        "--layout a --theme dark --size 1000x600 --menu menubar:Help",
    ),
    (
        "faz49-context-row-light",
        "--layout a --theme light --size 1000x600 --menu context@600,150 --hover 660,320",
    ),
    (
        "faz49-context-row-dark-tr",
        "--layout a --theme dark --lang tr --size 1000x600 --menu context@600,150",
    ),
    (
        "faz49-context-row-150",
        "--layout a --theme light --scale 1.5 --size 1500x900 --menu context@900,220",
    ),
    (
        "faz49-context-tab-light",
        "--layout a --theme light --size 1000x600 --menu context@365,67",
    ),
    (
        "faz49-context-tree-dark",
        "--layout b --theme dark --size 1000x600 --menu context@100,192",
    ),
    (
        "faz49-context-vis-light",
        "--layout c --theme light --state playing --size 1000x600 --custom spectrum,peak_meter,spectrogram,oscilloscope --menu context@120,200",
    ),
    // Faz 50: polish at small sizes and in Turkish.
    (
        "faz50-window-a-light-800-tr",
        "--layout a --theme light --lang tr --state playing --size 800x469",
    ),
    (
        "faz50-window-a-dark-800",
        "--layout a --theme dark --state playing --size 800x469",
    ),
    (
        "faz50-window-b-dark-800-tr",
        "--layout b --theme dark --lang tr --state playing --size 800x469",
    ),
    (
        "faz50-window-b-light-1000",
        "--layout b --theme light --state playing --size 1000x600",
    ),
    (
        "faz50-empty-light-640-tr",
        "--layout a --theme light --lang tr --state stopped --tab 3 --size 640x420",
    ),
    (
        "faz50-lyrics-search-light-tr",
        "--theme light --lang tr --dialog lyrics-search",
    ),
    (
        "faz50-lyrics-search-dark",
        "--theme dark --dialog lyrics-search",
    ),
    ("faz50-rip-light-tr", "--theme light --lang tr --dialog rip"),
];

/// Snapshots kept as golden images in `tests/golden/` (§20.3).
pub const GOLDEN: &[&str] = &[
    "a-light-menu-file",
    "a-dark-context",
    "a-light-playing",
    "a-light-paused",
    "a-dark-playing",
    "a-dark-stopped",
    "a-light-empty",
    "a-dark-800x469",
    // Faz 7: layout B.
    "b-light-playing",
    "b-dark-playing",
    "b-dark-empty",
    "b-light-tree-focus",
    "b-light-context-tree",
    "b-light-800x469",
    // Faz 8: tag editing windows.
    "dialog-properties-light",
    "dialog-properties-details-dark",
    "dialog-format-from-file-name-light",
];

/// Snapshot options of a matrix entry (fixture demo).
pub fn matrix_opts(name: &str, out: &std::path::Path) -> Option<SnapshotOpts> {
    let (_, argline) = MATRIX.iter().find(|(n, _)| *n == name)?;
    let mut argv: Vec<String> = vec!["--snapshot".into(), out.display().to_string()];
    argv.extend(argline.split_whitespace().map(String::from));
    argv.extend(["--fixture".into(), "demo".into()]);
    let parsed = crate::app::args::parse(argv);
    if parsed.errors.is_empty() {
        parsed.snapshot
    } else {
        None
    }
}

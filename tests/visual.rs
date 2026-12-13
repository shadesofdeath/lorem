//! Layout and pixel tests (§20.3).

use lorem::app::args::SnapshotOpts;
use lorem::app::model::PlayStatus;
use lorem::geom::Rect;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::ui::layout_a::{self, State};
use lorem::ui::state::LayoutKind;
use lorem::ui::theme::ThemeMode;

fn st() -> State {
    State::default()
}

#[test]
fn layout_a_default_window() {
    // 1280×800 window − 31 px caption = 1280×769 client.
    let r = layout_a::compute(1280, 769, &st());
    assert_eq!(r.chrome.menubar, Rect::new(0, 0, 1280, 20));
    assert_eq!(r.chrome.toolbar, Rect::new(0, 20, 1280, 30));
    assert_eq!(r.chrome.body, Rect::new(0, 50, 1280, 697));
    assert_eq!(r.chrome.status, Some(Rect::new(0, 747, 1280, 22)));
    assert_eq!(r.side, Rect::new(0, 50, 260, 697));
    assert_eq!(r.art, Rect::new(4, 54, 256, 256));
    assert_eq!(r.art_image, Rect::new(5, 55, 254, 254));
    assert_eq!(r.hsplit, Rect::new(4, 310, 256, 4));
    assert_eq!(r.props, Rect::new(4, 314, 256, 429));
    assert_eq!(r.vsplit, Rect::new(260, 50, 4, 697));
    assert_eq!(r.playlist_area, Rect::new(264, 50, 1016, 697));
    assert_eq!(r.tabs, Rect::new(264, 54, 1012, 24));
    assert_eq!(r.list_frame, Rect::new(264, 78, 1012, 665));
    assert_eq!(r.header, Rect::new(265, 78, 993, 20));
    assert_eq!(r.rows, Rect::new(265, 98, 993, 644));
    assert_eq!(r.scrollbar, Rect::new(1258, 78, 17, 664));
}

#[test]
fn layout_a_min_window() {
    // 800×500 window → 800×469 client; body 397.
    let r = layout_a::compute(800, 469, &st());
    assert_eq!(r.chrome.body, Rect::new(0, 50, 800, 397));
    assert_eq!(r.side.w, 260);
    assert_eq!(r.art, Rect::new(4, 54, 256, 256));
    assert_eq!(r.props, Rect::new(4, 314, 256, 129));
    assert!(r.props.h >= layout_a::PROPS_MIN);
    assert_eq!(r.playlist_area, Rect::new(264, 50, 536, 397));
    assert!(r.playlist_area.w >= layout_a::PLAYLIST_MIN);
    assert_eq!(r.chrome.status, Some(Rect::new(0, 447, 800, 22)));
}

#[test]
fn layout_a_side_limits() {
    let mut s = st();
    s.side_w = 400;
    let r = layout_a::compute(1280, 769, &s);
    assert_eq!(r.side.w, 400);
    assert_eq!(r.vsplit.x, 400);
    // At the minimum width the side panel gives way so the playlist keeps 400 px.
    let r = layout_a::compute(800, 469, &s);
    assert_eq!(r.side.w, 396);
    assert_eq!(r.playlist_area.w, 400);
    s.side_w = 120;
    assert_eq!(layout_a::compute(1280, 769, &s).side.w, 200);
    // Album art: 96–480 and ≤ body − 128.
    s.side_w = 260;
    s.art_h = 600;
    assert_eq!(layout_a::compute(1280, 769, &s).art.h, 480);
    assert_eq!(layout_a::compute(800, 469, &s).art.h, 397 - 128);
    s.art_h = 10;
    assert_eq!(layout_a::compute(1280, 769, &s).art.h, 96);
}

#[test]
fn layout_a_scaled() {
    let mut s = st();
    s.scale = 2.0;
    let r = layout_a::compute(2560, 1538, &s);
    assert_eq!(r.chrome.menubar.h, 40);
    // Borders stay one physical pixel: toolbar = 58 + 1, status = 42 + 1.
    assert_eq!(r.chrome.toolbar.h, 59);
    assert_eq!(r.chrome.status.map(|s| s.h), Some(43));
    assert_eq!(r.side.w, 520);
    assert_eq!(r.art.w, 512);
}

fn render(o: &SnapshotOpts) -> (u32, Vec<u32>) {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let t = lorem::ui::snapshot::render(&gfx, o).expect("render");
    (t.w, t.pixels().expect("pixels"))
}

fn at(px: &(u32, Vec<u32>), x: u32, y: u32) -> u32 {
    px.1[(y * px.0 + x) as usize] & 0x00FF_FFFF
}

#[test]
fn pixels_a_light_playing() {
    let o = SnapshotOpts {
        layout: LayoutKind::Classic,
        theme: ThemeMode::Light,
        state: PlayStatus::Playing,
        ..Default::default()
    };
    let p = render(&o);
    // Toolbar bottom border and status bar top border.
    assert_eq!(at(&p, 600, 49), 0xD9D9D9);
    assert_eq!(at(&p, 600, 747), 0xD9D9D9);
    // Paper Boats (selected) row: y 158..177; Harbour Lights (playing): y 120..139.
    assert_eq!(at(&p, 700, 167), 0x0078D7);
    assert_eq!(at(&p, 700, 129), 0xFFFFE1);
    // Active tab covers the strip line; inactive tabs keep it.
    assert_eq!(at(&p, 290, 77), 0xFFFFFF);
    assert_eq!(at(&p, 600, 77), 0xD9D9D9);
    // Side panel and splitters use chrome.bg.
    assert_eq!(at(&p, 262, 300), 0xF0F0F0);
    assert_eq!(at(&p, 100, 312), 0xF0F0F0);
}

#[test]
fn pixels_a_dark_and_stopped() {
    let o = SnapshotOpts {
        theme: ThemeMode::Dark,
        state: PlayStatus::Stopped,
        ..Default::default()
    };
    let p = render(&o);
    assert_eq!(at(&p, 600, 49), 0x33353A);
    assert_eq!(at(&p, 600, 747), 0x33353A);
    // Stopped: no playing row; the selected row uses the dark selection.
    assert_eq!(at(&p, 700, 129), 0x1A1B1E);
    assert_eq!(at(&p, 700, 167), 0x264040);
}

#[test]
fn layout_b_windows() {
    use lorem::ui::layout_b;
    // §7.5 at 1280×800 (client 1280×769) and 800×500 (client 800×469).
    let r = layout_b::compute(1280, 769, &layout_b::State::default());
    assert_eq!(r.library, Rect::new(0, 50, 240, 697));
    assert_eq!(r.search, Rect::new(6, 56, 228, 22));
    assert_eq!(r.tree, Rect::new(0, 82, 240, 665));
    assert_eq!(r.playlist_area, Rect::new(244, 50, 732, 697));
    assert_eq!(r.tabs, Rect::new(244, 50, 732, 24));
    assert_eq!(r.header, Rect::new(244, 74, 720, 20));
    assert_eq!(r.rows, Rect::new(244, 94, 720, 653));
    assert_eq!(r.right, Rect::new(980, 50, 300, 697));
    assert_eq!(r.art_image, Rect::new(986, 56, 288, 288));
    assert_eq!(r.lyrics_header, Rect::new(980, 354, 300, 22));
    let r = layout_b::compute(800, 469, &layout_b::State::default());
    assert_eq!(r.library.w, layout_b::LIB_MIN);
    assert_eq!(r.right.w, layout_b::RIGHT_MIN);
    assert_eq!(r.playlist_area, Rect::new(184, 50, 392, 397));
}

#[test]
fn pixels_b_dark_playing() {
    let o = SnapshotOpts {
        layout: LayoutKind::Advanced,
        theme: ThemeMode::Dark,
        state: PlayStatus::Playing,
        ..Default::default()
    };
    let p = render(&o);
    // §20.3: the active tab's top 2 px are the accent.
    assert_eq!(at(&p, 260, 50), 0x4DB6AC);
    assert_eq!(at(&p, 260, 51), 0x4DB6AC);
    assert_eq!(at(&p, 260, 52), 0x26272B);
    // Inactive tab strip: chrome.bg; panes: surface; splitters: chrome.bg.
    assert_eq!(at(&p, 600, 60), 0x222327);
    assert_eq!(at(&p, 200, 600), 0x1A1B1E);
    assert_eq!(at(&p, 242, 400), 0x222327);
    assert_eq!(at(&p, 978, 400), 0x222327);
    // Tree selection (Low Tide Radio, row 10) while the list has the focus.
    assert_eq!(at(&p, 150, 82 + 20 * 10 + 10), 0x2C2E33);
    // Paper Boats (selected, focused list): group header 40 + two rows of 20.
    assert_eq!(at(&p, 700, 94 + 40 + 40 + 10), 0x264040);
    // Search box background (dark #222327) inside its frame.
    assert_eq!(at(&p, 120, 67), 0x222327);
}

#[test]
fn pixels_b_light_tree_focus() {
    let o = SnapshotOpts {
        layout: LayoutKind::Advanced,
        theme: ThemeMode::Light,
        state: PlayStatus::Paused,
        pane: Some(lorem::ui::state::Pane::Tree),
        ..Default::default()
    };
    let p = render(&o);
    // The tree has the focus: Low Tide Radio uses `selection`, the list row is inactive.
    assert_eq!(at(&p, 150, 82 + 20 * 10 + 10), 0x0078D7);
    assert_eq!(at(&p, 700, 94 + 40 + 40 + 10), 0xD9D9D9);
    // Active tab top edge, header bottom line over the scrollbar corner.
    assert_eq!(at(&p, 260, 50), 0x0078D7);
}

#[test]
fn pixels_dialogs() {
    // Preferences › Library (light), focused, first folder selected.
    let o = SnapshotOpts {
        theme: ThemeMode::Light,
        dialog: Some("preferences:Library".into()),
        ..Default::default()
    };
    let p = render(&o);
    assert_eq!((p.0, p.1.len()), (720, 720 * 520), "720×520 client");
    assert_eq!(at(&p, 2, 2), 0xF0F0F0);
    assert_eq!(at(&p, 100, 22), 0x0078D7, "selected page");
    assert_eq!(at(&p, 300, 48), 0x0078D7, "selected folder");
    assert_eq!(at(&p, 600, 70), 0xFFFFFF, "list surface");
    assert_eq!(at(&p, 12, 100), 0xD9D9D9, "page list frame");

    // Library search (dark): focused query box, framed result list with the demo
    // query's results grouped by album.
    let o = SnapshotOpts {
        theme: ThemeMode::Dark,
        dialog: Some("library-search".into()),
        ..Default::default()
    };
    let p = render(&o);
    assert_eq!((p.0, p.1.len()), (760, 760 * 500), "760×500 client");
    assert_eq!(at(&p, 2, 2), 0x222327);
    assert_eq!(at(&p, 12, 20), 0x4DB6AC, "focused query box");
    assert_eq!(at(&p, 12, 100), 0x33353A, "list frame");
    // First group header (rows start at y 79): its title text is drawn.
    let mut ink = 0;
    for y in 82..98 {
        for x in 20..300 {
            if at(&p, x, y) != 0x1A1B1E {
                ink += 1;
            }
        }
    }
    assert!(ink > 50, "group title expected, {ink} pixels");
    // An unknown page is an error, not a blank image.
    let o = SnapshotOpts {
        dialog: Some("preferences:Output".into()),
        ..Default::default()
    };
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    assert!(lorem::ui::snapshot::render(&gfx, &o).is_err());
}

#[test]
fn pixels_tag_dialogs() {
    // Properties (light), Metadata tab, first row selected and focused.
    let o = SnapshotOpts {
        theme: ThemeMode::Light,
        dialog: Some("properties".into()),
        ..Default::default()
    };
    let p = render(&o);
    assert_eq!((p.0, p.1.len()), (560, 560 * 520), "560×520 client");
    assert_eq!(at(&p, 2, 2), 0xF0F0F0);
    // Active tab (x 14..) is the surface colour and opens into the table.
    assert_eq!(at(&p, 30, 20), 0xFFFFFF, "active tab");
    assert_eq!(at(&p, 30, 35), 0xFFFFFF, "no line under the active tab");
    assert_eq!(at(&p, 12, 100), 0xD9D9D9, "table frame");
    // Header 20 px from y 36, then rows of 19 px: row 0 selected.
    assert_eq!(at(&p, 400, 65), 0x0078D7, "selected row");
    assert_eq!(at(&p, 400, 120), 0xFFFFFF, "unselected row");
    // Bottom row: OK is the default button (accent border).
    assert_eq!(at(&p, 330, 485), 0x0078D7, "OK default border");

    // The darkest ink of the Title row's value (row 1: y 75..94).
    let darkest = |p: &(u32, Vec<u32>)| {
        let mut min = 0xFF;
        for y in 76..93 {
            for x in 168..300 {
                let c = at(p, x, y);
                min = min.min((c >> 16) & 0xFF).min((c >> 8) & 0xFF).min(c & 0xFF);
            }
        }
        min
    };
    assert!(darkest(&p) < 0x40, "editable values use the text colour");
    // Read-only: grey (`text.disabled` #A0A0A0) values.
    let o = SnapshotOpts {
        theme: ThemeMode::Light,
        dialog: Some("properties-readonly".into()),
        ..Default::default()
    };
    let p = render(&o);
    let d = darkest(&p);
    assert!(
        (0x90..=0xB0).contains(&d),
        "read-only values are grey, darkest {d:#x}"
    );

    // Format from file name (dark): 520×360, focused pattern box.
    let o = SnapshotOpts {
        theme: ThemeMode::Dark,
        dialog: Some("format-from-file-name".into()),
        ..Default::default()
    };
    let p = render(&o);
    assert_eq!((p.0, p.1.len()), (520, 520 * 360), "520×360 client");
    assert_eq!(at(&p, 2, 2), 0x222327);
    assert_eq!(at(&p, 68, 20), 0x4DB6AC, "focused pattern box");
    assert_eq!(at(&p, 12, 100), 0x33353A, "list frame");
}

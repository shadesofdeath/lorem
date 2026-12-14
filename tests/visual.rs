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

/// Colours equal within `tol` per channel (antialiased curves).
fn close(a: u32, b: u32, tol: u32) -> bool {
    [16, 8, 0]
        .iter()
        .all(|s| ((a >> s) & 0xFF).abs_diff((b >> s) & 0xFF) <= tol)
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
    assert_eq!(at(&p, 600, 49), 0xDCDDE1);
    assert_eq!(at(&p, 600, 747), 0xDCDDE1);
    // Paper Boats (selected) row: y 158..177, the accent tint; Harbour Lights
    // (playing): y 120..139, accent text on the unchanged background.
    assert_eq!(at(&p, 700, 167), 0xD6EAE7);
    assert_eq!(at(&p, 700, 129), 0xFFFFFF);
    // Active tab covers the strip line; inactive tabs keep it.
    assert_eq!(at(&p, 290, 77), 0xFFFFFF);
    assert_eq!(at(&p, 600, 77), 0xDCDDE1);
    // Side panel and splitters use chrome.bg.
    assert_eq!(at(&p, 262, 300), 0xF3F4F6);
    assert_eq!(at(&p, 100, 312), 0xF3F4F6);
    // Toolbar: the seekbar's round thumb (white disc, accent dot) at 1:23 of
    // 4:56 over the 4 px track; the track's rounded ends.
    let bar = layout_a::compute(1280, 769, &st()).chrome.toolbar;
    let seek = lorem::ui::layout::toolbar(bar, 1.0).seek;
    let parts = lorem::ui::layout::slider_parts(seek, 83.0 / 296.0, 1.0);
    let (cx, cy) = (parts.fill.right() as u32, (seek.y + 11) as u32);
    assert_eq!(at(&p, cx, cy), 0x00796B, "thumb dot");
    assert_eq!(at(&p, cx + 6, cy), 0xFFFFFF, "thumb disc");
    assert_eq!(at(&p, cx - 20, cy), 0x00796B, "fill");
    assert_eq!(at(&p, cx + 30, cy), 0xC9CCD1, "track");
    assert_eq!(at(&p, cx, cy - 13), 0xF3F4F6, "toolbar above the thumb");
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
    assert_eq!(at(&p, 150, 82 + 20 * 10 + 10), 0xD6EAE7);
    assert_eq!(at(&p, 700, 94 + 40 + 40 + 10), 0xE6E8EB);
    // The focused tree row's 1 px accent focus rectangle (inset 1).
    assert_eq!(at(&p, 150, 82 + 20 * 10 + 1), 0x00796B);
    // Active tab top edge, header bottom line over the scrollbar corner.
    assert_eq!(at(&p, 260, 50), 0x00796B);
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
    assert_eq!(at(&p, 2, 2), 0xF3F4F6);
    // Library is the eleventh page (rows of 20 from y 13; Display › Formatting
    // is listed under Display since Faz 36, › Colors and Fonts since Faz 42,
    // › Toolbar and › Menus since Faz 41, DSP › VST3 under DSP since Faz 38).
    assert_eq!(at(&p, 100, 13 + 10 * 20 + 10), 0xD6EAE7, "selected page");
    assert_eq!(at(&p, 100, 22), 0xFFFFFF, "General not selected");
    assert_eq!(at(&p, 300, 48), 0xD6EAE7, "selected folder");
    assert_eq!(at(&p, 600, 70), 0xFFFFFF, "list surface");
    assert_eq!(at(&p, 12, 100), 0xDCDDE1, "page list frame");

    // Preferences › Playback, a form page: the preamp slider (0 dB) is filled up
    // to its thumb, the crossfade slider (0 s) is not, and the same-album checkbox
    // is disabled while crossfade is 0. Dark: no light leftovers.
    let o = SnapshotOpts {
        theme: ThemeMode::Light,
        dialog: Some("preferences:Playback".into()),
        ..Default::default()
    };
    let p = render(&o);
    assert_eq!(at(&p, 100, 13 + 6 * 20 + 10), 0xD6EAE7, "Playback selected");
    assert_eq!(at(&p, 380, 76), 0x00796B, "preamp slider fill");
    assert_eq!(at(&p, 450, 198), 0xC9CCD1, "crossfade slider track");
    assert_eq!(at(&p, 204, 227), 0xA2A5AB, "disabled checkbox");
    let o = SnapshotOpts {
        theme: ThemeMode::Dark,
        dialog: Some("preferences:Playback".into()),
        ..Default::default()
    };
    let p = render(&o);
    assert_eq!(at(&p, 600, 400), 0x222327, "dark page");
    assert_eq!(at(&p, 400, 49), 0x2B2D31, "dark combo");
    assert_eq!(at(&p, 380, 76), 0x4DB6AC, "dark slider fill");
    assert_eq!(at(&p, 204, 227), 0x55575D, "dark disabled checkbox");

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
    // An unknown page is an error, not a blank image (Plugins is a page since
    // Faz 30).
    let o = SnapshotOpts {
        dialog: Some("preferences:Extensions".into()),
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
    assert_eq!(at(&p, 2, 2), 0xF3F4F6);
    // Active tab (x 14..) is the surface colour and opens into the table.
    assert_eq!(at(&p, 30, 20), 0xFFFFFF, "active tab");
    assert_eq!(at(&p, 30, 35), 0xFFFFFF, "no line under the active tab");
    assert_eq!(at(&p, 12, 100), 0xDCDDE1, "table frame");
    // Header 20 px from y 36, then rows of 19 px: row 0 selected.
    assert_eq!(at(&p, 400, 65), 0xD6EAE7, "selected row");
    assert_eq!(at(&p, 400, 120), 0xFFFFFF, "unselected row");
    // Bottom row: OK is the default button (accent border).
    assert_eq!(at(&p, 330, 485), 0x00796B, "OK default border");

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
    // Read-only: grey (`text.disabled` #A2A5AB) values.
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

#[test]
fn pixels_b_synced_lyrics() {
    use lorem::ui::layout_b;
    // §13.4 at 1:23 of Harbour Lights (Ek B): the active line is drawn in the
    // accent (Semibold) with its middle at a third of the lyrics view; the other
    // lines use text.secondary and no accent.
    let view = layout_b::compute(1280, 769, &layout_b::State::default()).lyrics_text;
    assert_eq!(view, Rect::new(990, 384, 280, 355));
    for (theme, accent, secondary) in [
        (ThemeMode::Dark, 0x4DB6AC, 0x909299),
        (ThemeMode::Light, 0x00796B, 0x63666D),
    ] {
        let o = SnapshotOpts {
            layout: LayoutKind::Advanced,
            theme,
            state: PlayStatus::Playing,
            ..Default::default()
        };
        let p = render(&o);
        let mut accent_rows = Vec::new();
        let mut secondary_rows = Vec::new();
        for y in view.y..view.y + view.h {
            for x in view.x..view.x + view.w {
                let c = at(&p, x as u32, y as u32);
                if c == accent {
                    accent_rows.push(y);
                } else if c == secondary {
                    secondary_rows.push(y);
                }
            }
        }
        let (Some(&top), Some(&bottom)) = (accent_rows.first(), accent_rows.last()) else {
            panic!("{theme:?}: no accent pixels in the lyrics view");
        };
        assert!(
            bottom - top < 22,
            "{theme:?}: the accent spans one line ({top}..{bottom})"
        );
        let third = view.y + view.h / 3;
        assert!(
            (top..=bottom).contains(&third)
                || (top - third).abs() <= 11
                || (bottom - third).abs() <= 11,
            "{theme:?}: the active line ({top}..{bottom}) sits at a third ({third})"
        );
        assert!(
            secondary_rows.iter().any(|&y| y < top - 11)
                && secondary_rows.iter().any(|&y| y > bottom + 11),
            "{theme:?}: lines above and below the active one use text.secondary"
        );
    }
}

#[test]
fn pixels_lyrics_dialogs() {
    // Search lyrics: 640×440, Artist box focused, three results with the first
    // selected while the list is not focused, Use is the default button.
    for (theme, bg, accent, border, line, header, selected, surface, thumb) in [
        (
            ThemeMode::Light,
            0xF3F4F6,
            0x00796B,
            0xD1D4D9,
            0xDCDDE1,
            0xFFFFFF,
            0xE6E8EB,
            0xFFFFFF,
            0xC4C7CC,
        ),
        (
            ThemeMode::Dark,
            0x222327,
            0x4DB6AC,
            0x3A3C41,
            0x33353A,
            0x26272B,
            0x2C2E33,
            0x1A1B1E,
            0x3A3C42,
        ),
    ] {
        let o = SnapshotOpts {
            theme,
            dialog: Some("lyrics-search".into()),
            ..Default::default()
        };
        let p = render(&o);
        // 760×480 since Faz 50 (§7.7: 640×440).
        assert_eq!((p.0, p.1.len()), (760, 760 * 480), "760×480 client");
        assert_eq!(at(&p, 2, 2), bg);
        // Artist box (68, 12) focused; Title box (442, 12) not.
        assert_eq!(at(&p, 150, 12), accent, "focused Artist box");
        assert_eq!(at(&p, 68, 20), accent, "focused Artist box");
        assert_eq!(at(&p, 520, 12), border, "Title box");
        assert_eq!(at(&p, 700, 39), border, "Search button");
        // Results list (12, 74, 470×359): header 20 px from y 75, rows of 19 px.
        assert_eq!(at(&p, 12, 200), line, "list frame");
        assert_eq!(at(&p, 100, 77), header, "list header");
        assert_eq!(at(&p, 300, 97), selected, "selected row (list not focused)");
        assert_eq!(at(&p, 300, 117), surface, "unselected row");
        assert_eq!(at(&p, 300, 300), surface, "empty list area");
        // Preview (494, 74, 254×359) with its scrollbar thumb at the top.
        assert_eq!(at(&p, 747, 200), line, "preview frame");
        assert_eq!(at(&p, 600, 77), header, "preview header");
        assert_eq!(at(&p, 741, 120), thumb, "preview scroll thumb");
        // Use (592, 445) is the default button: accent border; Cancel is not.
        assert_eq!(at(&p, 620, 445), accent, "Use default border");
        assert_eq!(at(&p, 700, 445), border, "Cancel border");

        // Edit lyrics: 520×480, the text box focused, Save the default button.
        let o = SnapshotOpts {
            theme,
            dialog: Some("lyrics-editor".into()),
            ..Default::default()
        };
        let p = render(&o);
        assert_eq!((p.0, p.1.len()), (520, 520 * 480), "520×480 client");
        assert_eq!(at(&p, 2, 2), bg);
        assert_eq!(at(&p, 200, 12), accent, "focused text box");
        assert_eq!(at(&p, 12, 200), accent, "focused text box");
        assert_eq!(at(&p, 400, 300), surface, "text box surface");
        assert_eq!(at(&p, 498, 100), thumb, "text box scroll thumb");
        assert_eq!(at(&p, 380, 445), accent, "Save default border");
        assert_eq!(at(&p, 470, 445), border, "Cancel border");
    }
}

#[test]
fn pixels_equalizer_dialog() {
    // Equalizer: 520×250, Enabled, the user preset "Late night", keyboard focus
    // on the 62 Hz slider (+3.5 dB), Save preset… the default button.
    for (theme, bg, accent, track, border, disc) in [
        (
            ThemeMode::Light,
            0xF3F4F6,
            0x00796B,
            0xC9CCD1,
            0xD1D4D9,
            0xFFFFFF,
        ),
        (
            ThemeMode::Dark,
            0x222327,
            0x4DB6AC,
            0x3A3C42,
            0x3A3C41,
            0x45474D,
        ),
    ] {
        let o = SnapshotOpts {
            theme,
            dialog: Some("equalizer".into()),
            ..Default::default()
        };
        let p = render(&o);
        assert_eq!((p.0, p.1.len()), (520, 520 * 250), "520×250 client");
        assert_eq!(at(&p, 2, 2), bg);
        // The checked box (12, 17, 13×13, 3 px corners): its left edge.
        assert_eq!(at(&p, 12, 21), accent, "Enabled checked");
        assert_ne!(at(&p, 12, 17), accent, "rounded corner");
        // 62 Hz slider (139, 73, 24×140): track x 149..153, the round 18 px
        // thumb at (142, 116) centred on (151, 125), fill from the 0 dB point
        // (y 143) up to the thumb centre.
        assert_eq!(at(&p, 150, 90), track, "track above the thumb");
        assert_eq!(
            at(&p, 150, 140),
            accent,
            "fill below the thumb (and its ring)"
        );
        assert_eq!(at(&p, 150, 160), track, "track below 0 dB");
        assert_eq!(at(&p, 151, 125), accent, "thumb dot");
        assert_eq!(at(&p, 151, 131), disc, "thumb disc below the dot");
        assert_eq!(at(&p, 145, 125), disc, "thumb disc left of the dot");
        // Preamp (−3 dB, thumb centred on y 158): the fill runs down from 0 dB
        // to the thumb.
        assert_eq!(at(&p, 31, 146), accent, "preamp fill");
        assert_eq!(at(&p, 31, 100), track, "preamp track");
        // Focus: a 1 px accent ring 2 px outside the focused thumb (outer
        // diameter 24); none around the 125 Hz slider's thumb.
        for (x, y) in [(151, 113), (151, 136), (139, 125), (162, 125)] {
            let c = at(&p, x, y);
            assert!(close(c, accent, 0x18), "focus ring at {x},{y}: {c:06X}");
        }
        // The 2 px gap inside the ring is cleared: no track, no fill.
        for (x, y) in [(151, 114), (141, 125), (151, 135), (161, 125)] {
            let c = at(&p, x, y);
            assert!(close(c, bg, 0x30), "focus ring gap at {x},{y}: {c:06X}");
        }
        let c125 = 109 + 2 * 42;
        assert_ne!(at(&p, c125 as u32, 113), accent, "unfocused slider");
        // Value label "+3.5" under the focused slider.
        let mut ink = 0;
        for y in 217..233 {
            for x in 130..172 {
                if at(&p, x, y) != bg {
                    ink += 1;
                }
            }
        }
        assert!(ink > 20, "value label expected, {ink} pixels");
        // Save preset… is the default button (accent border); Reset and the
        // combo (not focused) have control borders.
        assert_eq!(at(&p, 380, 12), accent, "Save preset… default border");
        assert_eq!(at(&p, 470, 12), border, "Reset border");
        assert_eq!(at(&p, 200, 12), border, "combo border");
        if theme == ThemeMode::Dark {
            // No light leftovers: nothing brighter than the dark text colour.
            let light = p.1.iter().filter(|&&c| {
                let c = c & 0x00FF_FFFF;
                (c >> 16) & 0xFF > 0xD0 && (c >> 8) & 0xFF > 0xD0 && c & 0xFF > 0xD0
            });
            assert_eq!(light.count(), 0, "light pixels in the dark theme");
        }
    }
}

#[test]
fn pixels_radio_dialog() {
    // Radio browser: 900×560, Top clicks with the 12 demo stations, Lantern
    // Coast Radio and Copperline Classics starred, Signal Garden (row 6) HLS,
    // row 2 selected in the focused station list.
    for (theme, bg, surface, accent, selection, nav_sel, border) in [
        (
            ThemeMode::Light,
            0xF3F4F6,
            0xFFFFFF,
            0x00796B,
            0xD6EAE7,
            0xE6E8EB,
            0xD1D4D9,
        ),
        (
            ThemeMode::Dark,
            0x222327,
            0x1A1B1E,
            0x4DB6AC,
            0x264040,
            0x2C2E33,
            0x3A3C41,
        ),
    ] {
        let o = SnapshotOpts {
            theme,
            dialog: Some("radio".into()),
            ..Default::default()
        };
        let p = render(&o);
        assert_eq!((p.0, p.1.len()), (900, 900 * 560), "900×560 client");
        assert_eq!(at(&p, 2, 2), bg);
        // Search row: the boxes, the combos and Search have control borders.
        assert_eq!(at(&p, 100, 8), border, "station name box");
        assert_eq!(at(&p, 300, 8), border, "Country combo");
        assert_eq!(at(&p, 500, 8), border, "Tag box");
        assert_eq!(at(&p, 650, 8), border, "Order combo");
        assert_eq!(at(&p, 770, 8), border, "Search button");
        // Left list (8, 39, 180×493): Top clicks selected, the list not focused.
        assert_eq!(at(&p, 150, 50), surface, "Favorites");
        assert_eq!(at(&p, 150, 70), nav_sel, "Top clicks (inactive selection)");
        // Stations (rows from y 60, 19 px): row 2 selected in the focused list.
        assert_eq!(at(&p, 660, 107), selection, "selected row");
        assert_eq!(at(&p, 660, 88), surface, "row 1");
        // Both themes: a solid 1 px accent focus rectangle.
        assert_eq!(at(&p, 198, 99), accent, "focus frame corner");
        let count = |x0: u32, y0: u32, x1: u32, y1: u32, f: &dyn Fn(u32) -> bool| {
            let mut n = 0;
            for y in y0..y1 {
                for x in x0..x1 {
                    if f(at(&p, x, y)) {
                        n += 1;
                    }
                }
            }
            n
        };
        // Filled stars (accent) on the favourites only (★ column x 197..221).
        let is_accent = |c: u32| c == accent;
        assert!(count(197, 60, 221, 79, &is_accent) > 3, "row 0 star");
        assert!(count(197, 117, 221, 136, &is_accent) > 3, "row 3 star");
        assert_eq!(count(197, 79, 221, 98, &is_accent), 0, "row 1 star");
        // The HLS row's text is `text.disabled`: no full-contrast ink, unlike
        // the row above it (Name column x 221..418).
        let strong = |c: u32| {
            let (r, g, b) = ((c >> 16) & 0xFF, (c >> 8) & 0xFF, c & 0xFF);
            match theme {
                ThemeMode::Dark => r > 0x80 && g > 0x80 && b > 0x80,
                _ => r < 0x90 && g < 0x90 && b < 0x90,
            }
        };
        assert!(count(221, 155, 418, 174, &strong) > 20, "row 5 ink");
        assert_eq!(count(221, 174, 418, 193, &strong), 0, "HLS row ink");
        // Status line: "12 stations".
        let ink = count(8, 532, 120, 560, &|c| c != bg);
        assert!(ink > 20, "status text expected, {ink} pixels");
        if theme == ThemeMode::Dark {
            // No light leftovers: nothing brighter than the dark text colour.
            let light = p.1.iter().filter(|&&c| {
                let c = c & 0x00FF_FFFF;
                (c >> 16) & 0xFF > 0xD0 && (c >> 8) & 0xFF > 0xD0 && c & 0xFF > 0xD0
            });
            assert_eq!(light.count(), 0, "light pixels in the dark theme");
        }
    }
}

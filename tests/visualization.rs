//! Faz 32 acceptance: the visualization panels of the custom layout. The
//! refresh timer runs only while playing with a panel on screen and the window
//! shown; ticks repaint only the panels; paused keeps the last picture; stopped
//! goes calm; the context menu options survive a restart. No engine here: the
//! demo model ticks the deterministic synthetic signal.

use lorem::app::commands::Cmd;
use lorem::app::controller::{vis_interval_ms, Controller, Effects, TIMER_VIS};
use lorem::app::model::{Model, PlayStatus};
use lorem::config::State;
use lorem::geom::Rect;
use lorem::library::tree::View;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::ui::hit::Hit;
use lorem::ui::hittest::hit_test;
use lorem::ui::layout_c::{Panel, Slot, Spec};
use lorem::ui::state::{LayoutKind, UiState};
use lorem::ui::theme::{SystemTheme, ThemeMode};
use lorem::ui::vis::{paint, Mode, VisCmd, VisKind};
use std::cell::Cell;

fn gfx() -> (ComGuard, Gfx) {
    let com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    (com, gfx)
}

thread_local! {
    static NOW: Cell<u64> = const { Cell::new(1_000_000) };
}

fn clock() -> u64 {
    NOW.with(Cell::get)
}

fn advance(ms: u64) {
    NOW.with(|n| n.set(n.get() + ms));
}

fn controller(gfx: &Gfx, status: PlayStatus) -> Controller {
    let m = Model::demo(status);
    let mut u = UiState::new(ThemeMode::Light, SystemTheme::default());
    u.tree = lorem::app::fixture::demo_tree(&m.store, View::default());
    let mut c = Controller::new(m, u);
    c.clock = clock;
    c.layout(gfx, 1280, 769);
    c.take_effects();
    c
}

/// The custom layout with `spec`'s panels (as Customize Layout's OK).
fn custom(c: &mut Controller, gfx: &Gfx, spec: Spec) {
    c.apply_custom_layout(gfx, spec);
}

fn spectrum_spec() -> Spec {
    let mut spec = Spec::default();
    spec.set_slot(Slot::LeftTop, Some(Panel::Spectrum));
    spec
}

fn vis_timers(fx: &Effects) -> Vec<Option<u32>> {
    fx.timers
        .iter()
        .filter(|t| t.0 == TIMER_VIS)
        .map(|t| t.1)
        .collect()
}

#[test]
fn the_timer_runs_only_while_playing_with_a_panel_shown() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx, PlayStatus::Playing);
    // Classic and Advanced: no panel, no timer.
    assert_eq!(c.vis_timer(), None);
    c.set_layout(&gfx, LayoutKind::Advanced);
    assert!(vis_timers(&c.take_effects()).is_empty());
    // The default custom layout has no visualization panel either.
    custom(&mut c, &gfx, Spec::default());
    assert!(vis_timers(&c.take_effects()).is_empty());
    assert_eq!(c.vis_timer(), None);
    // A spectrum panel while playing: 30 per second.
    custom(&mut c, &gfx, spectrum_spec());
    let fx = c.take_effects();
    assert_eq!(vis_timers(&fx), vec![Some(vis_interval_ms(30))]);
    assert_eq!(c.vis_timer(), Some(31));
    // Nothing changes: no new timer request.
    c.timer(&gfx, TIMER_VIS);
    assert!(vis_timers(&c.take_effects()).is_empty());
    // Paused: the timer stops, the picture stays.
    c.exec(&gfx, Cmd::Pause);
    assert_eq!(c.m.status, PlayStatus::Paused);
    assert_eq!(vis_timers(&c.take_effects()), vec![None]);
    // Playing again, then minimized (or in the tray): stopped too.
    c.exec(&gfx, Cmd::Pause);
    assert_eq!(vis_timers(&c.take_effects()), vec![Some(31)]);
    c.set_window_shown(false);
    c.take_effects();
    assert_eq!(c.vis_timer(), None);
    c.set_window_shown(true);
    assert_eq!(vis_timers(&c.take_effects()), vec![Some(31)]);
    // 60 per second from the preferences.
    c.set_vis_refresh(60);
    assert_eq!(vis_timers(&c.take_effects()), vec![Some(15)]);
    // An unknown rate falls back to 30.
    c.set_vis_refresh(45);
    assert_eq!(vis_timers(&c.take_effects()), vec![Some(31)]);
    // Back to a layout without the panel.
    c.set_layout(&gfx, LayoutKind::Classic);
    assert_eq!(vis_timers(&c.take_effects()), vec![None]);
    // Stopped: no timer even with the panel.
    custom(&mut c, &gfx, spectrum_spec());
    c.exec(&gfx, Cmd::Stop);
    c.take_effects();
    assert_eq!(c.vis_timer(), None);
}

#[test]
fn ticks_repaint_only_the_panels_and_paused_keeps_the_picture() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx, PlayStatus::Playing);
    let mut spec = spectrum_spec();
    spec.set_slot(Slot::RightBottom, Some(Panel::PeakMeter));
    custom(&mut c, &gfx, spec);
    c.take_effects();
    let r = c.f.c.expect("custom rects");
    let panels = [r.spectrum, r.peak_meter];
    assert!(panels.iter().all(|p| !p.is_empty()));
    assert!(r.spectrogram.is_empty() && r.oscilloscope.is_empty());
    for _ in 0..4 {
        advance(33);
        c.timer(&gfx, TIMER_VIS);
    }
    let fx = c.take_effects();
    assert!(!fx.redraw_all);
    assert!(!fx.dirty.is_empty());
    assert!(
        fx.dirty
            .iter()
            .all(|d| panels.iter().any(|p| p.intersect(d) == *d)),
        "{:?}",
        fx.dirty
    );
    assert_eq!(c.u.vis.mode, Mode::Live);
    // The next ticks repaint only what moves: the bars, not the scales.
    advance(33);
    c.timer(&gfx, TIMER_VIS);
    let fx = c.take_effects();
    let live = c.vis_live_rects();
    assert_eq!(fx.dirty, live);
    let meter = paint::live_rect(VisKind::PeakMeter, r.peak_meter, c.u.scale, 2);
    assert!(live.contains(&meter), "{live:?}");
    assert!(meter.h * 4 < r.peak_meter.h, "{meter:?}");
    let spectrum = paint::live_rect(VisKind::Spectrum, r.spectrum, c.u.scale, 2);
    assert!(r.spectrum.intersect(&spectrum) == spectrum && spectrum.h < r.spectrum.h);
    let level = c.u.vis.spectrum.level.clone();
    assert!(
        level.iter().any(|&l| l > -60.0),
        "the synthetic signal shows"
    );
    let meter = c.u.vis.meter.peak;
    // Paused: ticks change nothing (the timer is stopped anyway).
    c.exec(&gfx, Cmd::Pause);
    c.take_effects();
    advance(500);
    c.timer(&gfx, TIMER_VIS);
    let fx = c.take_effects();
    assert!(fx.dirty.is_empty(), "{:?}", fx.dirty);
    assert_eq!(c.u.vis.spectrum.level, level);
    assert_eq!(c.u.vis.meter.peak, meter);
    assert_eq!(c.u.vis.mode, Mode::Live);
    // Stopped: calm, and the panels repaint once.
    c.exec(&gfx, Cmd::Stop);
    let fx = c.take_effects();
    assert_eq!(c.u.vis.mode, Mode::Idle);
    assert!(fx
        .dirty
        .iter()
        .any(|d| panels.iter().any(|p| p.intersects(d))));
}

#[test]
fn panels_hit_test_and_open_their_menus() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx, PlayStatus::Playing);
    let mut spec = Spec::default();
    spec.set_slot(Slot::LeftTop, Some(Panel::Spectrum));
    spec.set_slot(Slot::LeftBottom, Some(Panel::PeakMeter));
    spec.set_slot(Slot::RightTop, Some(Panel::Spectrogram));
    spec.set_slot(Slot::RightBottom, Some(Panel::Oscilloscope));
    custom(&mut c, &gfx, spec);
    let r = c.f.c.expect("custom rects");
    for kind in VisKind::ALL {
        let p = kind.rect(&r);
        assert!(!p.is_empty(), "{kind:?}");
        let (x, y) = (p.x + p.w / 2, p.y + p.h / 2);
        assert_eq!(hit_test(&c.m, &c.u, &c.f, x, y), Hit::Vis(kind));
    }
    // The playlist is untouched between them.
    assert!(!matches!(hit_test(&c.m, &c.u, &c.f, 600, 400), Hit::Vis(_)));
}

#[test]
fn options_change_save_and_come_back() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx, PlayStatus::Playing);
    custom(&mut c, &gfx, spectrum_spec());
    c.take_effects();
    // Defaults: no [visualization] section.
    let st = c.state_out(&State::default());
    assert_eq!(st.visualization, Default::default());
    let text = toml::to_string(&st).expect("toml");
    assert!(!text.contains("[visualization]"), "{text}");
    for cmd in [
        VisCmd::Bars(64),
        VisCmd::SpectrumPeaks,
        VisCmd::Range(VisKind::PeakMeter, 90),
        VisCmd::Range(VisKind::Spectrogram, 120),
        VisCmd::ScopeStereo(true),
        VisCmd::ScopeSpan(40),
    ] {
        c.exec(&gfx, Cmd::Vis(cmd));
        let fx = c.take_effects();
        assert!(fx.save_state, "{cmd:?} saves");
        let p = c.f.c.expect("rects").spectrum;
        assert!(fx.dirty.iter().all(|d| p.intersect(d) == *d), "{cmd:?}");
    }
    // The same value again changes nothing.
    c.exec(&gfx, Cmd::Vis(VisCmd::Bars(64)));
    assert!(!c.take_effects().save_state);
    let o = c.u.vis.opts;
    let st = c.state_out(&State::default());
    let text = toml::to_string(&st).expect("toml");
    assert!(text.contains("[visualization]"), "{text}");
    assert!(text.contains("scope_channels = \"stereo\""), "{text}");
    // A restart reads them back.
    let back: State = toml::from_str(&text).expect("parse");
    let mut d = controller(&gfx, PlayStatus::Stopped);
    d.apply_state(&back);
    assert_eq!(d.u.vis.opts, o);
    assert_eq!(o.bars, 64);
    assert!(!o.spectrum_peaks);
    assert_eq!(
        (o.meter_range, o.spectrogram_range, o.scope_ms),
        (90, 120, 40)
    );
    // Unknown or out-of-range values keep the defaults.
    let odd: State = toml::from_str(
        "[visualization]\nspectrum_bars = 7\nmeter_range_db = 33\nscope_channels = \"quad\"\nscope_ms = 99\n",
    )
    .expect("parse");
    d.apply_state(&odd);
    assert_eq!(d.u.vis.opts, lorem::ui::vis::Options::default());
}

#[test]
fn the_panels_fit_the_smallest_window() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx, PlayStatus::Playing);
    let mut spec = Spec::default();
    spec.set_slot(Slot::LeftTop, Some(Panel::Spectrum));
    spec.set_slot(Slot::LeftBottom, Some(Panel::PeakMeter));
    spec.set_slot(Slot::RightTop, Some(Panel::Spectrogram));
    spec.set_slot(Slot::RightBottom, Some(Panel::Oscilloscope));
    custom(&mut c, &gfx, spec);
    for (w, h, scale) in [(800, 469, 1.0f32), (1200, 704, 1.5)] {
        c.u.scale = scale;
        c.layout(&gfx, w, h);
        c.take_effects();
        let r = c.f.c.expect("custom rects");
        let client = Rect::new(0, 0, w, h);
        for kind in VisKind::ALL {
            let p = kind.rect(&r);
            assert!(client.intersect(&p) == p, "{kind:?} {p:?}");
            assert!(p.w >= 1 && p.h >= 1, "{kind:?} {p:?}");
        }
        for _ in 0..3 {
            advance(33);
            c.timer(&gfx, TIMER_VIS);
        }
        let shown = c.vis_shown();
        let (sw, sh) = shown.spectrogram.expect("spectrogram shown");
        assert_eq!((c.u.vis.spectrogram.w, c.u.vis.spectrogram.h), (sw, sh));
    }
}

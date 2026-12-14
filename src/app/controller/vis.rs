//! Visualization panels of the custom layout (Faz 32): the refresh timer, the
//! analysis tick, the panels' context menu commands and their options in
//! `state.toml`.
//!
//! README §5.3 allows the window at most one redraw per second while playing;
//! the visualization panels are the deliberate exception the user asked for: a
//! timer of 30 (or 60) ticks per second runs only while a panel is on screen,
//! the track plays (not paused) and the window is neither minimized nor hidden,
//! and each tick repaints only the panels' rectangles.
//!
//! TODO(Faz 32): with software rendering at 175 % one spectrum panel costs about
//! 2–2.4 % of a core and all four panels about 17–21 %: the cost follows the
//! pixels the panels repaint (fill, raster, copy). Scrolling the spectrogram's
//! picture instead of redrawing it, and filling the bars as one geometry, would
//! lower it; hardware rendering was not measured.

use super::Controller;
use crate::app::model::PlayStatus;
use crate::config::state::VisualizationState;
use crate::geom::Rect;
use crate::ui::state::LayoutKind;
use crate::ui::vis::synth::Synth;
use crate::ui::vis::{Options, Shown, VisCmd, VisKind, REFRESH_CHOICES};

/// The visualization refresh timer (ids 1–10 and 25 are taken).
pub const TIMER_VIS: usize = 32;

/// Timer interval for `hz` ticks per second: a little under `1000 / hz`, so that
/// the 15.6 ms system tick does not round 33 ms up to 47 ms (21 per second).
pub fn interval_ms(hz: u32) -> u32 {
    if hz >= 60 {
        15
    } else {
        31
    }
}

/// The refresh timer and the synthetic signal's clock.
#[derive(Debug)]
pub(super) struct VisTimer {
    /// Interval of the running timer (ms), `None` while stopped.
    running: Option<u32>,
    /// `display.vis_refresh_hz`.
    hz: u32,
    /// The main window is on screen (not minimized, not hidden in the tray).
    window_shown: bool,
    /// Without an engine (demo fixture): the synthetic signal's position and the
    /// clock at the last tick.
    synth_ms: u64,
    last_tick: Option<u64>,
}

impl Default for VisTimer {
    fn default() -> VisTimer {
        VisTimer {
            running: None,
            hz: 30,
            window_shown: true,
            synth_ms: 0,
            last_tick: None,
        }
    }
}

impl Controller {
    /// The window layer tells whether the main window is on screen (every
    /// event; the timer stops while it is minimized or in the tray).
    pub fn set_window_shown(&mut self, shown: bool) {
        self.vis_timer.window_shown = shown;
    }

    /// `display.vis_refresh_hz` (30 or 60): a running timer takes the new rate
    /// at the next event.
    pub fn set_vis_refresh(&mut self, hz: u32) {
        self.vis_timer.hz = if REFRESH_CHOICES.contains(&hz) {
            hz
        } else {
            REFRESH_CHOICES[0]
        };
    }

    /// The interval of the running visualization timer (`None`: stopped).
    pub fn vis_timer(&self) -> Option<u32> {
        self.vis_timer.running
    }

    /// The visualization panels on screen and their sizes.
    pub fn vis_shown(&self) -> Shown {
        match (self.u.layout, self.f.c.as_ref()) {
            (LayoutKind::Custom, Some(r)) => Shown::of(r, self.u.scale),
            _ => Shown::default(),
        }
    }

    /// The rectangles of the visualization panels on screen.
    pub fn vis_rects(&self) -> Vec<Rect> {
        match (self.u.layout, self.f.c.as_ref()) {
            (LayoutKind::Custom, Some(r)) => VisKind::ALL
                .iter()
                .map(|k| k.rect(r))
                .filter(|r| !r.is_empty())
                .collect(),
            _ => Vec::new(),
        }
    }

    fn dirty_vis(&mut self) {
        for r in self.vis_rects() {
            self.dirty(r);
        }
    }

    /// The parts of the panels on screen that a tick changes.
    pub fn vis_live_rects(&self) -> Vec<Rect> {
        match (self.u.layout, self.f.c.as_ref()) {
            (LayoutKind::Custom, Some(r)) => {
                let ch = self.u.vis.meter.channels;
                VisKind::ALL
                    .iter()
                    .filter(|k| !k.rect(r).is_empty())
                    .map(|k| crate::ui::vis::paint::live_rect(*k, k.rect(r), self.u.scale, ch))
                    .filter(|r| !r.is_empty())
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    /// After every event: the tap copies samples while a panel is shown, the
    /// panels go calm when playback stops, and the timer runs only while it
    /// should.
    pub(super) fn sync_vis(&mut self) {
        let shown = self.vis_shown();
        let any = shown.any();
        if let Some(tap) = self.player.tap() {
            if tap.enabled() != any {
                tap.enable(any);
            }
        }
        if any {
            self.u.vis.fit(&shown);
        }
        if self.m.status == PlayStatus::Stopped && self.u.vis.reset() {
            self.dirty_vis();
        }
        let want = any && self.m.status == PlayStatus::Playing && self.vis_timer.window_shown;
        let interval = want.then(|| interval_ms(self.vis_timer.hz));
        if interval != self.vis_timer.running {
            self.fx.timers.push((super::TIMER_VIS, interval));
            self.vis_timer.running = interval;
            if interval.is_none() {
                self.vis_timer.last_tick = None;
            }
        }
    }

    /// The timer fired: analyse what was heard since the last tick and repaint
    /// the panels (only their changing parts) when they changed.
    pub(super) fn vis_tick(&mut self) {
        let shown = self.vis_shown();
        if !shown.any() || self.m.status != PlayStatus::Playing {
            return;
        }
        let before = (self.u.vis.mode, self.u.vis.meter.channels);
        let changed = match self.player.tap() {
            Some(tap) => self.u.vis.tick(&*tap, &shown),
            None => {
                let now = (self.clock)();
                let pos = self.m.now.as_ref().map_or(0, |n| n.position_ms);
                let t = &mut self.vis_timer;
                let step = t.last_tick.map_or(0, |l| now.saturating_sub(l).min(250));
                t.synth_ms = (t.synth_ms + step).max(pos);
                t.last_tick = Some(now);
                let src = Synth::at_ms(t.synth_ms, true);
                self.u.vis.tick(&src, &shown)
            }
        };
        if !changed {
            return;
        }
        if (self.u.vis.mode, self.u.vis.meter.channels) == before {
            for r in self.vis_live_rects() {
                self.dirty(r);
            }
        } else {
            // A new picture (live after the calm one, DoP, other channels).
            self.dirty_vis();
        }
    }

    /// A panel's context menu command.
    pub(super) fn exec_vis(&mut self, cmd: VisCmd) {
        if self.u.vis.opts.apply(cmd) {
            self.u.vis.options_changed();
            self.fx.save_state = true;
            self.dirty_vis();
        }
    }

    /// `[visualization]` of `state.toml`: unset or unknown values keep the
    /// defaults.
    pub(super) fn apply_vis_state(&mut self, v: &VisualizationState) {
        let d = Options::default();
        let o = Options {
            bars: v.spectrum_bars.unwrap_or(d.bars),
            spectrum_peaks: v.spectrum_peaks.unwrap_or(d.spectrum_peaks),
            spectrum_range: v.spectrum_range_db.unwrap_or(d.spectrum_range),
            meter_peaks: v.meter_peaks.unwrap_or(d.meter_peaks),
            meter_range: v.meter_range_db.unwrap_or(d.meter_range),
            spectrogram_range: v.spectrogram_range_db.unwrap_or(d.spectrogram_range),
            scope_stereo: v
                .scope_channels
                .as_deref()
                .map_or(d.scope_stereo, |s| s.trim().eq_ignore_ascii_case("stereo")),
            scope_ms: v.scope_ms.unwrap_or(d.scope_ms),
        };
        self.u.vis.opts = o.sanitized();
    }

    /// The options for `state.toml` (no section while they are the defaults).
    pub(super) fn vis_state_out(&self) -> VisualizationState {
        let o = self.u.vis.opts;
        if o == Options::default() {
            return VisualizationState::default();
        }
        VisualizationState {
            spectrum_bars: Some(o.bars),
            spectrum_peaks: Some(o.spectrum_peaks),
            spectrum_range_db: Some(o.spectrum_range),
            meter_peaks: Some(o.meter_peaks),
            meter_range_db: Some(o.meter_range),
            spectrogram_range_db: Some(o.spectrogram_range),
            scope_channels: Some(if o.scope_stereo { "stereo" } else { "mono" }.to_string()),
            scope_ms: Some(o.scope_ms),
        }
    }

    /// Snapshot mode: the panels primed with the synthetic signal up to the
    /// playing position ([`crate::ui::vis::prime`]).
    pub fn prime_vis(&mut self) {
        let shown = self.vis_shown();
        let ms = self.m.now.as_ref().map_or(0, |n| n.position_ms);
        crate::ui::vis::prime(
            &mut self.u.vis,
            &shown,
            self.m.status != PlayStatus::Stopped,
            ms,
        );
    }
}

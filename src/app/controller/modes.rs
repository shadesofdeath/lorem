//! Playback extras (Faz 43) in the window: Playback › A-B loop, Stop after ›
//! Current album / End of queue / Stop on error and Seek › Intro scan (the
//! model side is [`crate::app::playmodes`]).

use super::Controller;
use crate::app::playmodes::{self, SetB, StopMode};
use crate::sys::d2d::Gfx;
use crate::util::text::format_duration;

impl Controller {
    /// Set A; the status bar says where (or why not).
    pub(super) fn ab_set_a(&mut self) {
        if let Some(why) = self.m.ab_blocked() {
            self.message(why.text());
            return;
        }
        if playmodes::set_a(&mut self.m) {
            self.player.set_loop(&self.m);
        }
        match self.m.ab() {
            Some(l) if l.b_ms.is_some() => self.ab_looping_message(),
            Some(l) => self.message(crate::t!("modes.ab_a_set", time = format_duration(l.a_ms))),
            None => {}
        }
        self.ab_changed();
    }

    /// Set B and loop: playback goes back to A at once.
    pub(super) fn ab_set_b(&mut self) {
        if let Some(why) = self.m.ab_blocked() {
            self.message(why.text());
            return;
        }
        match playmodes::set_b(&mut self.m) {
            SetB::Looping | SetB::Swapped => {
                self.player.set_loop(&self.m);
                self.ab_looping_message();
            }
            SetB::TooShort => self.message(crate::t!("modes.ab_too_short")),
            SetB::NoA => self.message(crate::t!("modes.ab_need_a")),
        }
        self.ab_changed();
    }

    /// Clear A-B loop: the track plays on from where it is.
    pub(super) fn ab_clear(&mut self) {
        if playmodes::clear_ab(&mut self.m) {
            self.player.set_loop(&self.m);
            self.message(crate::t!("modes.ab_cleared"));
            self.ab_changed();
        }
    }

    fn ab_looping_message(&mut self) {
        if let Some((a, b)) = self.m.ab_span() {
            self.message(crate::t!(
                "modes.ab_looping",
                a = format_duration(a),
                b = format_duration(b)
            ));
        }
    }

    /// The seekbar marks and the status bar follow the loop.
    fn ab_changed(&mut self) {
        self.dirty(self.f.toolbar.seek);
        self.dirty_status();
    }

    /// Stop after › Current track / Current album / End of queue.
    pub(super) fn toggle_stop_mode(&mut self, mode: StopMode) {
        playmodes::toggle_stop(&mut self.m, mode);
        self.player.refresh_next(&self.m, &mut self.rng);
    }

    /// Stop after › Stop on error (`playback.stop_on_error`, saved).
    pub(super) fn toggle_stop_on_error(&mut self) {
        self.m.extras.stop_on_error = !self.m.extras.stop_on_error;
        self.fx.save_state = true;
    }

    /// Seek › Intro scan: on, a track past its intro moves on at the next
    /// position tick.
    pub(super) fn toggle_intro_scan(&mut self, gfx: &Gfx) {
        let had_loop = self.m.ab_span().is_some();
        if playmodes::toggle_intro_scan(&mut self.m) {
            if had_loop {
                self.player.set_loop(&self.m);
                self.dirty(self.f.toolbar.seek);
            }
            let n = self.m.extras.intro_scan_ms / 1000;
            self.message(crate::t!("modes.intro_on", n = n));
        } else {
            self.message(crate::t!("modes.intro_off"));
        }
        self.dirty_status();
        self.intro_tick(gfx);
    }

    /// Intro scan: the playing track has played its intro, so the next one
    /// starts (or a stop mode ends playback).
    pub(super) fn intro_tick(&mut self, gfx: &Gfx) {
        if !playmodes::intro_over(&self.m) {
            return;
        }
        let out = self.player.end_intro(&mut self.m, &mut self.rng);
        self.follow_outcome(gfx, out);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Controller, TIMER_POSITION};
    use crate::app::commands::Cmd;
    use crate::app::model::{Model, PlayStatus};
    use crate::sys::com::ComGuard;
    use crate::sys::d2d::Gfx;
    use crate::ui::state::UiState;
    use crate::ui::theme::{SystemTheme, ThemeMode};

    fn controller(gfx: &Gfx) -> Controller {
        let m = Model::demo(PlayStatus::Playing);
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let mut c = Controller::new(m, u);
        c.layout(gfx, 1280, 769);
        c.take_effects();
        c
    }

    fn message(c: &Controller) -> Option<String> {
        c.u.message.as_ref().map(|m| m.0.clone())
    }

    fn at(c: &mut Controller, ms: u64) {
        if let Some(n) = c.m.now.as_mut() {
            n.position_ms = ms;
        }
    }

    /// Playback › A-B loop from the menu or a shortcut: A, then B makes the
    /// loop (the status bar says so), Clear ends it, Stop ends it too.
    #[test]
    fn ab_commands_make_and_clear_the_loop() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        c.exec(&gfx, Cmd::AbSetB);
        assert_eq!(message(&c).as_deref(), Some("A-B loop: set A first"));
        at(&mut c, 60_000);
        c.exec(&gfx, Cmd::AbSetA);
        assert_eq!(
            message(&c).as_deref(),
            Some("A-B loop: A at 1:00; Set B starts the loop")
        );
        at(&mut c, 60_050);
        c.exec(&gfx, Cmd::AbSetB);
        assert_eq!(
            message(&c).as_deref(),
            Some("A-B loop: B must be at least 0.1 s from A")
        );
        at(&mut c, 90_000);
        c.exec(&gfx, Cmd::AbSetB);
        assert_eq!(message(&c).as_deref(), Some("A-B loop: 1:00 – 1:30"));
        assert_eq!(c.m.ab_span(), Some((60_000, 90_000)));
        assert!(crate::ui::fmt::status_left(&c.m).ends_with(" | A-B"));
        c.exec(&gfx, Cmd::AbClear);
        assert_eq!(message(&c).as_deref(), Some("A-B loop cleared"));
        assert_eq!(c.m.ab(), None);
        c.exec(&gfx, Cmd::AbSetA);
        at(&mut c, 120_000);
        c.exec(&gfx, Cmd::AbSetB);
        c.exec(&gfx, Cmd::Stop);
        assert_eq!(c.m.ab(), None);
        c.exec(&gfx, Cmd::AbSetA);
        assert_eq!(message(&c).as_deref(), Some("A-B loop: nothing is playing"));
    }

    /// Seek › Intro scan: at the intro's length the position tick starts the
    /// next track, which starts its own intro; off, the track plays on.
    #[test]
    fn intro_scan_moves_on_at_the_position_tick() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        c.exec(&gfx, Cmd::Next);
        let first = c.m.now.as_ref().and_then(|n| n.item).expect("playing");
        c.exec(&gfx, Cmd::IntroScan);
        assert_eq!(
            message(&c).as_deref(),
            Some("Intro scan: 10 seconds of each track")
        );
        assert!(crate::ui::fmt::status_left(&c.m).ends_with(" | Intro scan"));
        at(&mut c, 9_990);
        c.timer(&gfx, TIMER_POSITION);
        assert_eq!(c.m.now.as_ref().and_then(|n| n.item), Some(first));
        at(&mut c, 10_005);
        c.timer(&gfx, TIMER_POSITION);
        assert_eq!(c.m.now.as_ref().and_then(|n| n.item), Some(first + 1));
        assert_eq!(c.m.now.as_ref().map(|n| n.position_ms), Some(0));
        // Paused: it waits.
        at(&mut c, 12_000);
        c.exec(&gfx, Cmd::Pause);
        c.timer(&gfx, TIMER_POSITION);
        assert_eq!(c.m.now.as_ref().and_then(|n| n.item), Some(first + 1));
        c.exec(&gfx, Cmd::Pause);
        c.timer(&gfx, TIMER_POSITION);
        assert_eq!(c.m.now.as_ref().and_then(|n| n.item), Some(first + 2));
        // Off: the track plays on.
        c.exec(&gfx, Cmd::IntroScan);
        assert_eq!(message(&c).as_deref(), Some("Intro scan off"));
        at(&mut c, 40_000);
        c.timer(&gfx, TIMER_POSITION);
        assert_eq!(c.m.now.as_ref().and_then(|n| n.item), Some(first + 2));
        // On again past the intro: the next track at once.
        c.exec(&gfx, Cmd::IntroScan);
        assert_eq!(c.m.now.as_ref().and_then(|n| n.item), Some(first + 3));
        // Stop after › Current track applies to intro scan's ends too.
        c.exec(&gfx, Cmd::StopAfterCurrent);
        at(&mut c, 10_000);
        c.timer(&gfx, TIMER_POSITION);
        assert_eq!(c.m.status, PlayStatus::Stopped);
    }

    /// Stop after: one mode at a time; Stop on error is a saved setting and
    /// a reloaded `config.toml` sets it and the intro length.
    #[test]
    fn stop_modes_and_settings() {
        use crate::config::settings::{IntroScan, Settings};
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        c.exec(&gfx, Cmd::StopAfterAlbum);
        assert!(c.m.extras.stop_after_album);
        c.exec(&gfx, Cmd::StopAfterCurrent);
        assert!(c.m.stop_after_current && !c.m.extras.stop_after_album);
        c.exec(&gfx, Cmd::StopOnError);
        assert!(c.m.extras.stop_on_error);
        assert!(c.take_effects().save_state, "saved");
        let s = c.settings_out(&Settings::default());
        assert!(s.playback.stop_on_error);
        let mut s = Settings::default();
        s.playback.intro_scan_s = IntroScan::S30;
        c.reapply_settings(&gfx, &s, &[crate::app::reapply::Reapply::PlaybackModes]);
        assert!(!c.m.extras.stop_on_error);
        assert_eq!(c.m.extras.intro_scan_ms, 30_000);
        c.apply_settings(&Settings::default());
        assert_eq!(c.m.extras.intro_scan_ms, 10_000);
    }
}

//! Sleep timer (Faz 24): Playback › Sleep timer pauses playback after 15–90
//! minutes, the volume falling over the last half minute so the music fades
//! away instead of stopping, or stops playback when the playing track ends.
//! For this session only (not saved).

use super::{Controller, TIMER_SLEEP};
use crate::app::model::PlayStatus;
use crate::app::playback;
use crate::sys::d2d::Gfx;

/// The minutes Playback › Sleep timer offers.
pub const SLEEP_MINUTES: [u16; 5] = [15, 30, 45, 60, 90];
/// How long the fade before the pause lasts.
pub const SLEEP_FADE_MS: u64 = 30_000;
/// The quietest point of the fade, under the volume setting.
pub const SLEEP_FLOOR_DB: f32 = -50.0;
/// Volume steps while fading (the engine ramps each one over 10 ms).
const FADE_STEP_MS: u64 = 250;
/// Longest single wait of the countdown timer.
const LONG_WAIT_MS: u64 = 60_000;

/// The fade's gain `left` ms before the pause: 0 dB at the start of the fade,
/// falling faster towards the end (the square of the elapsed fraction, so
/// the first seconds stay near the set volume).
pub fn fade_gain_db(left: u64) -> f32 {
    if left >= SLEEP_FADE_MS {
        return 0.0;
    }
    let gone = 1.0 - left as f32 / SLEEP_FADE_MS as f32;
    SLEEP_FLOOR_DB * gone * gone
}

impl Controller {
    /// Playback › Sleep timer › n minutes (`0` = Off).
    pub(super) fn set_sleep(&mut self, minutes: u16) {
        let had = self.m.sleep.minutes > 0 || self.m.sleep.after_track;
        if self.m.sleep.after_track {
            self.m.sleep.after_track = false;
            self.player.refresh_next(&self.m, &mut self.rng);
        }
        self.wake_volume();
        if minutes == 0 {
            self.m.sleep.minutes = 0;
            self.fx.timers.push((TIMER_SLEEP, None));
            if had {
                self.message(crate::t!("main.sleep_off"));
            }
            return;
        }
        let now = (self.clock)();
        self.m.sleep.minutes = minutes;
        self.m.sleep.at = now + u64::from(minutes) * 60_000;
        self.arm_sleep(now);
        self.message(crate::tn!(
            "main.sleep_set",
            u64::from(minutes),
            minutes = minutes
        ));
    }

    /// Playback › Sleep timer › End of current track.
    pub(super) fn sleep_after_track(&mut self) {
        self.m.sleep.minutes = 0;
        self.fx.timers.push((TIMER_SLEEP, None));
        self.wake_volume();
        self.m.sleep.after_track = true;
        self.player.refresh_next(&self.m, &mut self.rng);
        self.message(crate::t!("main.sleep_after_track"));
    }

    /// Time left before the sleep timer pauses playback.
    pub fn sleep_left_ms(&self) -> Option<u64> {
        (self.m.sleep.minutes > 0).then(|| self.m.sleep.at.saturating_sub((self.clock)()))
    }

    /// The countdown is in its fade.
    fn sleep_fading(&self) -> bool {
        self.sleep_left_ms().is_some_and(|l| l < SLEEP_FADE_MS)
    }

    fn arm_sleep(&mut self, now: u64) {
        let left = self.m.sleep.at.saturating_sub(now);
        let wait = if left > SLEEP_FADE_MS {
            (left - SLEEP_FADE_MS).min(LONG_WAIT_MS)
        } else {
            FADE_STEP_MS.min(left.max(1))
        };
        self.fx.timers.push((TIMER_SLEEP, Some(wait.max(1) as u32)));
    }

    /// `TIMER_SLEEP`: the countdown, its fade and the pause at the end.
    pub(super) fn sleep_tick(&mut self, gfx: &Gfx) {
        if self.m.sleep.minutes == 0 {
            self.fx.timers.push((TIMER_SLEEP, None));
            return;
        }
        let now = (self.clock)();
        let left = self.m.sleep.at.saturating_sub(now);
        if left > 0 {
            if self.m.status == PlayStatus::Playing {
                self.sleep_gain(fade_gain_db(left));
            }
            self.arm_sleep(now);
            return;
        }
        self.m.sleep.minutes = 0;
        self.fx.timers.push((TIMER_SLEEP, None));
        if self.m.status == PlayStatus::Playing {
            // The gain stays down through the pause's own fade; resuming
            // brings the volume back (`wake_volume`).
            self.sleep_gain(SLEEP_FLOOR_DB);
            self.transport(gfx, |m, _| playback::pause(m));
            self.message(crate::t!("main.sleep_paused"));
        } else {
            self.wake_volume();
        }
    }

    fn sleep_gain(&mut self, db: f32) {
        if (self.m.sleep.gain_db - db).abs() > 0.01 {
            self.m.sleep.gain_db = db;
            self.player.set_volume(self.m.engine_volume_db());
        }
    }

    /// Back to the set volume (the timer was changed, or playback resumes
    /// outside the fade).
    pub(super) fn wake_volume(&mut self) {
        if self.m.sleep.gain_db != 0.0 {
            self.m.sleep.gain_db = 0.0;
            self.player.set_volume(self.m.engine_volume_db());
        }
    }

    /// Before the engine starts or resumes: a fade left over from the timer
    /// ends (unless the countdown is still fading).
    pub(super) fn sleep_resume(&mut self) {
        if self.m.status == PlayStatus::Playing && !self.sleep_fading() {
            self.wake_volume();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fade_falls_faster_towards_the_end() {
        assert_eq!(fade_gain_db(SLEEP_FADE_MS), 0.0);
        assert_eq!(fade_gain_db(10 * 60_000), 0.0);
        assert_eq!(fade_gain_db(0), SLEEP_FLOOR_DB);
        let half = fade_gain_db(SLEEP_FADE_MS / 2);
        assert!((half - SLEEP_FLOOR_DB / 4.0).abs() < 0.01, "{half}");
        let mut last = 0.0;
        for left in (0..=SLEEP_FADE_MS).rev().step_by(1000) {
            let g = fade_gain_db(left);
            assert!(g <= last);
            last = g;
        }
    }
}

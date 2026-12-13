//! Resume points of long tracks (Faz 24, [`crate::app::positions`]): the
//! playing long track's position is watched each second; when another track
//! starts or playback stops, it is kept (or forgotten near either end), and
//! starting a long track from its beginning continues where it was left.

use super::Controller;
use crate::app::model::PlayStatus;
use crate::app::positions::Positions;

/// A track that starts this close to its beginning may be moved to its
/// resume point (a gapless start reports a few hundred milliseconds).
const START_SLACK_MS: u64 = 2_000;

impl Controller {
    /// Follows the playing long track; keeps the place of the one left.
    pub(super) fn watch_resume(&mut self) {
        let playing = self
            .m
            .now
            .as_ref()
            .filter(|_| self.m.status != PlayStatus::Stopped)
            .filter(|n| !n.info.is_stream() && Positions::long_enough(n.duration_ms))
            .map(|n| (n.track, n.info.key(), n.duration_ms, n.position_ms));
        let left = match (&self.resume_left, &playing) {
            (Some(old), Some(new)) => old.0 != new.0,
            (Some(_), None) => true,
            _ => false,
        };
        if left {
            self.commit_resume();
        }
        self.resume_left = playing;
    }

    /// The watched track's last position becomes its resume point (exit, or
    /// another track starts).
    pub fn commit_resume(&mut self) {
        if let Some((_, key, duration, pos)) = self.resume_left.take() {
            let now = crate::sys::time::unix_now();
            self.positions.left_at(&key, duration, pos, now);
            if self.positions.is_dirty() {
                self.fx.save_positions = true;
            }
        }
    }

    /// A long track starting from its beginning continues at its resume point
    /// (not when the same track is restarted while it plays). Returns whether
    /// the position moved.
    pub(super) fn resume_long_track(&mut self) -> bool {
        let restarted = self.resume_left.as_ref().map(|r| r.0);
        let Some(n) = self.m.now.as_mut() else {
            return false;
        };
        if n.position_ms >= START_SLACK_MS
            || n.info.is_stream()
            || !Positions::long_enough(n.duration_ms)
            || restarted == Some(n.track)
        {
            return false;
        }
        let Some(pos) = self.positions.get(&n.info.key()) else {
            return false;
        };
        if pos >= n.duration_ms {
            return false;
        }
        n.position_ms = pos;
        let text = crate::t!(
            "main.resumed",
            time = crate::util::text::format_duration(pos)
        );
        self.message(text);
        true
    }
}

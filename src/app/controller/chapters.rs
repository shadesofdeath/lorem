//! Chapters (Faz 24): the playing track's chapter marks (MP4, ID3v2 `CHAP`,
//! Vorbis `CHAPTERxxx`, read by the window in the background) show as gaps
//! in the seekbar and in Playback › Chapters, with Next / Previous chapter.

use super::Controller;
use crate::app::model::Chapters;
use crate::app::playback;
use crate::tags::chapters::Chapter;

/// Window message: the chapters asked for are read (`wparam`: request number).
pub const APP_CHAPTERS: u32 = 21;

/// Previous chapter within this much of a chapter's start goes to the one
/// before; later it goes back to the start of the current one.
pub const RESTART_MS: u64 = 3_000;

impl Controller {
    /// The chapters read for track `track` (store id; `0` with an empty list
    /// clears them while the next track's are read).
    pub fn set_chapters(&mut self, track: u32, list: Vec<Chapter>) {
        let new = Chapters { track, list };
        if self.m.chapters == new {
            return;
        }
        self.m.chapters = new;
        self.dirty(self.f.toolbar.seek);
        self.dirty_status();
    }

    /// Moves playback to `ms` in the playing track (also a plugin's `seek`).
    pub(super) fn seek_ms(&mut self, ms: u64) {
        if !playback::can_seek(&self.m) {
            return;
        }
        if let Some(n) = self.m.now.as_mut() {
            n.position_ms = ms.min(n.duration_ms);
        }
        self.player.seek(&mut self.m, (self.clock)());
        self.dirty(self.f.toolbar.seek);
        self.dirty_status();
    }

    /// Playback › Chapters › chapter `i`.
    pub(super) fn go_to_chapter(&mut self, i: usize) {
        if let Some(start) = self.m.chapters().get(i).map(|c| c.start_ms) {
            self.seek_ms(start);
        }
    }

    /// Playback › Chapters › Next chapter (nothing after the last).
    pub(super) fn next_chapter(&mut self) {
        if let Some(i) = self.m.chapter_at() {
            self.go_to_chapter(i + 1);
        }
    }

    /// Playback › Chapters › Previous chapter: the start of this chapter, or
    /// of the one before within [`RESTART_MS`] of it.
    pub(super) fn previous_chapter(&mut self) {
        let Some(i) = self.m.chapter_at() else {
            return;
        };
        let pos = self.m.now.as_ref().map(|n| n.position_ms).unwrap_or(0);
        let start = self.m.chapters()[i].start_ms;
        if pos > start + RESTART_MS || i == 0 {
            self.go_to_chapter(i);
        } else {
            self.go_to_chapter(i - 1);
        }
    }
}

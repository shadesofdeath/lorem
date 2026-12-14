//! Tag editing (§11): the selection the Properties window and the tag tools
//! work on, tag writes (held back while their file plays) and their results.

use super::Controller;
use crate::app::model::PlayStatus;
use crate::app::tagger::Batch;
use crate::library::track::TrackInfo;
use std::sync::Arc;

/// Status text while a write waits for its file to stop playing (§11), in
/// English; the message shown is in the interface language (`tags.queued`).
pub const QUEUED: &str = "Tag update queued (file in use)";

/// Tracks whose tags live in their own file: not streams, not audio CD tracks
/// and not regions of a CUE image (whose metadata comes from the cue sheet).
pub fn taggable(t: &TrackInfo) -> bool {
    !t.is_stream() && !t.is_cdda() && t.subsong == 0 && t.start_ms == 0 && t.end_ms.is_none()
}

/// `Cannot write tags: <file> (<reason>)`, with the number of other failures
/// (in the interface language, §18; the reason as the tag writer words it).
pub(super) fn cannot_write(errors: &[(String, String)]) -> Option<String> {
    let (path, reason) = errors.first()?;
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let msg = crate::t!("tags.cannot_write", name = name, reason = reason);
    Some(match errors.len() - 1 {
        0 => msg,
        more => crate::t!("tags.and_more", text = msg, count = more),
    })
}

impl Controller {
    /// Selected tracks of the active playlist in playlist order, each file once;
    /// streams are left out.
    pub fn tag_selection(&self) -> Vec<Arc<TrackInfo>> {
        let Some(p) = self.m.active_playlist() else {
            return Vec::new();
        };
        let mut seen = std::collections::HashSet::new();
        p.selected()
            .into_iter()
            .filter_map(|i| p.items.get(i))
            .filter_map(|&id| self.m.store.get(id))
            .filter(|t| !t.is_stream() && seen.insert(t.key().to_lowercase()))
            .cloned()
            .collect()
    }

    /// The engine has the file open (playing or paused).
    fn file_in_use(&self, path: &str) -> bool {
        self.m.status != PlayStatus::Stopped
            && self
                .m
                .now
                .as_ref()
                .is_some_and(|n| n.info.path.eq_ignore_ascii_case(path))
    }

    /// Hands tag edits to the writer. A file that is playing waits until the
    /// track changes (`Tag update queued (file in use)`).
    pub fn write_tags(&mut self, batch: Batch) {
        self.note_external_writes(&batch);
        self.write_tags_noted(batch);
    }

    /// [`Self::write_tags`] once the fields written to files with external
    /// tags are noted (Faz 47).
    pub(super) fn write_tags_noted(&mut self, batch: Batch) {
        let mut now = Vec::new();
        let mut queued = false;
        for (path, edits) in batch {
            if self.file_in_use(&path) {
                queued = true;
                match self
                    .tag_deferred
                    .iter_mut()
                    .find(|(p, _)| p.eq_ignore_ascii_case(&path))
                {
                    Some((_, e)) => e.extend(edits),
                    None => self.tag_deferred.push((path, edits)),
                }
            } else {
                now.push((path, edits));
            }
        }
        if queued {
            self.message(crate::t!("tags.queued").to_string());
        }
        if !now.is_empty() {
            self.fx.tag_writes.push(now);
        }
    }

    /// Writes waiting for a file that is no longer playing go to the writer.
    pub(super) fn flush_deferred_tags(&mut self) {
        if self.tag_deferred.is_empty() {
            return;
        }
        let (busy, ready): (Batch, Batch) = std::mem::take(&mut self.tag_deferred)
            .into_iter()
            .partition(|(p, _)| self.file_in_use(p));
        self.tag_deferred = busy;
        if !ready.is_empty() {
            self.fx.tag_writes.push(ready);
        }
    }

    /// Writes still waiting (exit: written once playback has stopped).
    pub fn take_deferred_tags(&mut self) -> Batch {
        std::mem::take(&mut self.tag_deferred)
    }

    /// Library › Tagging › Auto track number: 1..N over the selection in
    /// playlist order, Total tracks = N.
    pub(super) fn auto_track_number(&mut self) {
        let paths: Vec<String> = self
            .tag_selection()
            .iter()
            .filter(|t| taggable(t))
            .map(|t| t.path.clone())
            .collect();
        if paths.is_empty() {
            return;
        }
        self.write_tags(crate::app::tagedit::auto_number_edits(&paths));
    }

    /// Library › Tagging › Import ratings and play counts (Faz 24): the
    /// window has the library read the selected files' tags.
    pub(super) fn import_tag_stats(&mut self) {
        let items: Vec<(String, String)> = self
            .tag_selection()
            .iter()
            .filter(|t| taggable(t))
            .map(|t| (t.key(), t.path.clone()))
            .collect();
        if !items.is_empty() {
            self.fx.import_tag_stats.extend(items);
        }
    }

    /// Library › Tagging › Write ratings and play counts (Faz 24): the
    /// library's values into the selected files' tags; a track the library
    /// has no rating or play count for leaves that tag as it is.
    pub(super) fn export_tag_stats(&mut self) {
        let batch: Batch = self
            .tag_selection()
            .iter()
            .filter(|t| taggable(t) && (t.rating > 0 || t.play_count > 0))
            .map(|t| {
                let edit = crate::tags::write::Edit::Stats {
                    rating: (t.rating > 0).then_some(t.rating.min(5)),
                    play_count: (t.play_count > 0).then_some(t.play_count),
                };
                (t.path.clone(), vec![edit])
            })
            .collect();
        if batch.is_empty() {
            self.message(crate::t!("tags.no_stats"));
            return;
        }
        self.write_tags(batch);
    }

    /// The import from tags finished (Faz 24): a status bar summary.
    pub fn tag_stats_imported(&mut self, report: &crate::app::library::TagStatsReport) {
        let text = if report.ratings == 0 && report.plays == 0 {
            crate::tn!(
                "tags.stats_nothing",
                report.read as u64,
                count = report.read
            )
        } else {
            crate::t!(
                "tags.stats_imported",
                ratings = report.ratings,
                plays = report.plays
            )
        };
        self.message(if report.failed > 0 {
            crate::t!("tags.stats_failed", text = text, count = report.failed)
        } else {
            text
        });
    }

    /// Results of the tag writer: the new tags reach the open playlists and the
    /// library; failures are reported in the status bar. Files that cannot be
    /// tagged at all (`unwritable`, with their edits) go to external tags as
    /// `[tagging] when_unwritable` says (Faz 47).
    pub fn tags_written(
        &mut self,
        results: Vec<(String, Result<TrackInfo, String>)>,
        unwritable: Vec<(String, Vec<crate::tags::write::Edit>)>,
    ) {
        let mut fresh = Vec::new();
        let mut errors = Vec::new();
        for (path, r) in results {
            match r {
                Ok(t) => fresh.push(t),
                Err(e) => errors.push((path, e)),
            }
        }
        let ok: Vec<String> = fresh.iter().map(|t| t.path.clone()).collect();
        let failed: Vec<String> = errors.iter().map(|(p, _)| p.clone()).collect();
        let mut routed = self.external_after_write(&ok, &failed, unwritable);
        if self.ext.mode == crate::config::settings::WhenUnwritable::Never {
            routed.clear();
        }
        routed.retain(|(_, _, e)| e.iter().any(crate::library::external::keeps));
        errors.retain(|(p, _)| !routed.iter().any(|(r, _, _)| r.eq_ignore_ascii_case(p)));
        if let Some(msg) = cannot_write(&errors) {
            self.message(msg);
        }
        self.unwritable(routed);
        if fresh.is_empty() {
            return;
        }
        let paths: Vec<String> = fresh.iter().map(|t| t.path.clone()).collect();
        self.fx.tagged.extend(fresh.iter().cloned());
        self.refresh_tracks(fresh);
        let playing = self
            .m
            .now
            .as_ref()
            .is_some_and(|n| paths.iter().any(|p| p.eq_ignore_ascii_case(&n.info.path)));
        if playing {
            // New ReplayGain values apply to the playing track at once.
            self.player.refresh_audio(&self.m, &mut self.rng);
        } else {
            self.player.reload_next(&paths, &self.m, &mut self.rng);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_text_names_the_first_file() {
        assert_eq!(cannot_write(&[]), None);
        let one = vec![("C:\\M\\a.flac".to_string(), "Access denied".to_string())];
        assert_eq!(
            cannot_write(&one).as_deref(),
            Some("Cannot write tags: a.flac (Access denied)")
        );
        let mut two = one.clone();
        two.push(("C:\\M\\b.flac".into(), "File in use".into()));
        assert_eq!(
            cannot_write(&two).as_deref(),
            Some("Cannot write tags: a.flac (Access denied) and 1 more")
        );
    }

    #[test]
    fn cue_regions_and_streams_are_not_taggable() {
        let file = TrackInfo {
            path: "C:\\a.flac".into(),
            ..Default::default()
        };
        assert!(taggable(&file));
        let region = TrackInfo {
            end_ms: Some(1000),
            ..file.clone()
        };
        assert!(!taggable(&region));
        let stream = TrackInfo {
            path: "http://radio/x".into(),
            ..Default::default()
        };
        assert!(!taggable(&stream));
    }
}

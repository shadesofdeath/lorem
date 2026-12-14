//! External tags (Faz 47): tag edits of tracks that cannot be tagged — a
//! format without a tag writer, a read-only file or medium, a CUE sheet
//! track — kept in the library instead, as `[tagging] when_unwritable` says
//! (ask, store in the library, or report and keep nothing).
//!
//! The track store applies the overlays to every track it takes in; the
//! library service keeps them (`external_tags` in `library.db`) and stores
//! tracks with them applied. A file that can be written again gets its
//! external tags with Library › Tagging › Write external tags to files; a
//! write of a field to such a file drops that field's external value (the
//! file has the newer one). Moves and renames by the organizer carry them.

use super::tags::taggable;
use super::Controller;
use crate::app::tagger::Batch;
use crate::config::settings::WhenUnwritable;
use crate::library::external::{self, Entry, ExternalTags, Overlay};
use crate::library::track::TrackInfo;
use crate::tags::write::Edit;
use std::collections::{HashMap, HashSet};

/// Tag edits of a track that cannot be tagged: (path, subsong, edits).
pub type Unwritable = (String, u32, Vec<Edit>);

/// What the controller keeps for external tags.
#[derive(Clone, Debug, Default)]
pub(crate) struct ExternalState {
    pub mode: WhenUnwritable,
    /// Files with external tags being written (lower-case path → the fields
    /// written): a successful write drops those fields' external values.
    touched: HashMap<String, Vec<String>>,
    /// Files whose external tags are being written to them (Write external
    /// tags to files): a failure is reported, not kept again.
    exporting: HashSet<String>,
}

/// Snapshot mode (`--external-tags`): the first demo track keeps a genre and
/// a mood in the library.
pub fn demo_external(m: &crate::app::model::Model) -> Vec<Entry> {
    let Some(t) = m
        .active_playlist()
        .and_then(|p| p.items.first())
        .and_then(|&id| m.store.get(id))
    else {
        return Vec::new();
    };
    let mut o = Overlay::new();
    o.insert("Genre".into(), vec!["Ambient".into()]);
    o.insert("MOOD".into(), vec!["Calm".into()]);
    vec![(t.path.clone(), t.subsong, o)]
}

/// Files read for the bulk tag editor with the values the library keeps on
/// top (Faz 47).
pub fn with_external(
    ext: &ExternalTags,
    files: Vec<(String, Result<crate::tags::fields::Fields, String>)>,
) -> Vec<(String, Result<crate::tags::fields::Fields, String>)> {
    if ext.is_empty() {
        return files;
    }
    files
        .into_iter()
        .map(|(p, r)| {
            let r = r.map(|mut f| {
                if let Some(o) = ext.get(&p, 0) {
                    external::apply_fields(&mut f, o);
                }
                f
            });
            (p, r)
        })
        .collect()
}

impl Controller {
    /// `[tagging] when_unwritable`.
    pub fn set_when_unwritable(&mut self, mode: WhenUnwritable) {
        self.ext.mode = mode;
    }

    /// The tracks the window shows keep their external tags from now on (the
    /// library's list at start-up).
    pub fn external_loaded(&mut self, entries: Vec<Entry>) {
        self.m
            .store
            .replace_external(ExternalTags::from_entries(entries));
        self.external_shown();
    }

    /// The lists, the status bar and the title show new values.
    fn external_shown(&mut self) {
        self.u.invalidate_lists();
        self.m.forget_durations();
        self.u.prepare(&self.m);
        if let Some(n) = self.m.now.as_mut() {
            if let Some(info) = self.m.store.get(n.track) {
                n.info = info.clone();
            }
        }
        self.fx.title = true;
        self.redraw_all();
    }

    /// Tag edits for tracks that cannot be tagged, as the setting says:
    /// kept in the library, asked about (the window asks and answers with
    /// [`Controller::store_external`] or [`Controller::external_declined`]),
    /// or reported.
    pub fn unwritable(&mut self, items: Vec<Unwritable>) {
        let items: Vec<Unwritable> = items
            .into_iter()
            .filter(|(_, _, e)| e.iter().any(external::keeps))
            .collect();
        if items.is_empty() {
            return;
        }
        match self.ext.mode {
            WhenUnwritable::Library => self.store_external(items),
            WhenUnwritable::Ask => self.fx.ask_external.extend(items),
            WhenUnwritable::Never => self.external_declined(&items),
        }
    }

    /// Keeps the edits of tracks that cannot be tagged as their external
    /// tags (on top of those they have).
    pub fn store_external(&mut self, items: Vec<Unwritable>) {
        let mut stored = 0;
        let mut skipped = 0;
        for (path, subsong, edits) in items {
            skipped += usize::from(edits.iter().any(|e| !external::keeps(e)));
            let change = external::from_edits(&edits);
            if change.is_empty() {
                continue;
            }
            let o = external::merged(self.m.store.external().get(&path, subsong), &change);
            self.m.store.set_external(&path, subsong, o.clone());
            self.fx.external.push((path, subsong, o));
            stored += 1;
        }
        if stored == 0 {
            return;
        }
        let mut text = crate::tn!("external.stored", stored as u64, count = stored);
        if skipped > 0 {
            text = crate::t!("external.stored_partly", text = text, count = skipped);
        }
        self.message(text);
        self.external_shown();
    }

    /// The edits of tracks that cannot be tagged are not kept (Don't save,
    /// or No to the question).
    pub fn external_declined(&mut self, items: &[Unwritable]) {
        let errors: Vec<(String, String)> = items
            .iter()
            .map(|(p, _, _)| (p.clone(), crate::t!("external.cannot_tag").to_string()))
            .collect();
        if let Some(msg) = super::tags::cannot_write(&errors) {
            self.message(msg);
        }
    }

    /// Before a write: the fields it writes to files that have external
    /// tags (their external values go once the write succeeds).
    pub(super) fn note_external_writes(&mut self, batch: &Batch) {
        if self.m.store.external().is_empty() {
            return;
        }
        for (path, edits) in batch {
            if self.m.store.external().get(path, 0).is_none() {
                continue;
            }
            let fields: Vec<String> = edits
                .iter()
                .filter_map(|e| match e {
                    Edit::Set { name, .. } | Edit::Remove { name } => {
                        crate::tags::fields::canonical_name(name)
                    }
                    _ => None,
                })
                .collect();
            self.ext
                .touched
                .entry(path.to_lowercase())
                .or_default()
                .extend(fields);
        }
    }

    /// After a write: the files written drop the external values of the
    /// fields written; the files that cannot be tagged are returned with
    /// their edits unless they were being exported (those stay as they
    /// were and are reported).
    pub(super) fn external_after_write(
        &mut self,
        ok: &[String],
        failed: &[String],
        unwritable: Vec<(String, Vec<Edit>)>,
    ) -> Vec<Unwritable> {
        for path in ok {
            let lower = path.to_lowercase();
            self.ext.exporting.remove(&lower);
            let Some(fields) = self.ext.touched.remove(&lower) else {
                continue;
            };
            let Some(mut o) = self.m.store.external().get(path, 0).cloned() else {
                continue;
            };
            let before = o.len();
            o.retain(|k, _| !fields.contains(k));
            if o.len() != before {
                self.m.store.set_external(path, 0, o.clone());
                self.fx.external.push((path.clone(), 0, o));
            }
        }
        let mut exported = Vec::new();
        for path in failed {
            let lower = path.to_lowercase();
            self.ext.touched.remove(&lower);
            if self.ext.exporting.remove(&lower) {
                exported.push(lower);
            }
        }
        unwritable
            .into_iter()
            .filter(|(p, _)| !exported.contains(&p.to_lowercase()))
            .map(|(p, e)| (p, 0, e))
            .collect()
    }

    /// The selection's tracks that have external tags.
    fn external_selection(&self) -> Vec<(TrackInfo, Overlay)> {
        self.command_selection()
            .into_iter()
            .filter_map(|t| {
                let o = self.m.store.external().get(&t.path, t.subsong)?.clone();
                Some((TrackInfo::clone(&t), o))
            })
            .collect()
    }

    /// Library › Tagging › Write external tags to files: the selected files
    /// that can be written again get their external tags (which then go);
    /// CUE sheet tracks keep theirs.
    pub(super) fn export_external(&mut self) {
        let picked = self.external_selection();
        if picked.is_empty() {
            self.message(crate::t!("external.none_selected").to_string());
            return;
        }
        let mut batch: Batch = Vec::new();
        let mut regions = 0;
        for (t, o) in picked {
            if !taggable(&t) {
                regions += 1;
                continue;
            }
            let lower = t.path.to_lowercase();
            self.ext.exporting.insert(lower.clone());
            self.ext.touched.insert(lower, o.keys().cloned().collect());
            batch.push((t.path.clone(), external::to_edits(&o)));
        }
        if regions > 0 {
            self.message(crate::tn!(
                "external.regions_kept",
                regions as u64,
                count = regions
            ));
        }
        if !batch.is_empty() {
            // Not through `write_tags`: the fields written are noted above.
            self.write_tags_noted(batch);
        }
    }

    /// Library › Tagging › Clear external tags: the selected tracks show
    /// their files' tags again.
    pub(super) fn clear_external(&mut self) {
        let picked = self.external_selection();
        if picked.is_empty() {
            self.message(crate::t!("external.none_selected").to_string());
            return;
        }
        let n = picked.len();
        for (t, _) in picked {
            self.m
                .store
                .set_external(&t.path, t.subsong, Overlay::new());
            self.fx
                .external
                .push((t.path.clone(), t.subsong, Overlay::new()));
            if !self
                .fx
                .refresh
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&t.path))
            {
                self.fx.refresh.push(t.path.clone());
            }
        }
        self.message(crate::tn!("external.cleared", n as u64, count = n));
    }

    /// Files the organizer moved (Faz 22): their external tags follow (the
    /// library moves its own with the renames).
    pub(super) fn external_moved(&mut self, moved: &[(String, String)]) {
        if self.m.store.external().is_empty() {
            return;
        }
        for (old, new) in moved {
            self.m.store.rename_external(old, new);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::app::commands::Cmd;
    use crate::app::controller::Controller;
    use crate::app::model::{Model, PlayStatus};
    use crate::config::settings::{QuickMode, QuickTag, WhenUnwritable};
    use crate::library::external::Overlay;
    use crate::library::track::TrackInfo;
    use crate::sys::com::ComGuard;
    use crate::sys::d2d::Gfx;
    use crate::tags::write::Edit;
    use crate::ui::state::UiState;
    use crate::ui::theme::{SystemTheme, ThemeMode};

    fn controller() -> (ComGuard, Gfx, Controller) {
        let com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let m = Model::demo(PlayStatus::Stopped);
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let mut c = Controller::new(m, u);
        c.layout(&gfx, 1280, 769);
        c.take_effects();
        (com, gfx, c)
    }

    fn message(c: &Controller) -> String {
        c.u.message
            .as_ref()
            .map(|(m, _)| m.clone())
            .unwrap_or_default()
    }

    /// The first row's track.
    fn first(c: &Controller) -> TrackInfo {
        let p = c.m.active_playlist().expect("playlist");
        TrackInfo::clone(c.m.store.get(p.items[0]).expect("track"))
    }

    fn genre(name: &str) -> Vec<Edit> {
        vec![
            Edit::Set {
                name: "Genre".into(),
                values: vec![name.into()],
            },
            Edit::Cover { data: vec![1] },
        ]
    }

    /// The write failed because the file cannot be tagged.
    fn failed(c: &mut Controller, path: &str, edits: Vec<Edit>) {
        c.tags_written(
            vec![(path.to_string(), Err("Access is denied".to_string()))],
            vec![(path.to_string(), edits)],
        );
    }

    /// The three answers of `[tagging] when_unwritable` for a file the
    /// writer could not tag (a stand-in for a read-only one).
    #[test]
    fn the_setting_decides_what_happens_to_edits_of_files_that_cannot_be_tagged() {
        let (_com, _gfx, mut c) = controller();
        let t = first(&c);
        // Don't save: reported as before, nothing kept.
        c.set_when_unwritable(WhenUnwritable::Never);
        failed(&mut c, &t.path, genre("Jazz"));
        let fx = c.take_effects();
        assert!(fx.external.is_empty() && fx.ask_external.is_empty());
        assert!(
            message(&c).starts_with("Cannot write tags"),
            "{}",
            message(&c)
        );
        assert!(c.m.store.external().is_empty());
        // Ask: the window asks; No reports the file.
        c.set_when_unwritable(WhenUnwritable::Ask);
        c.message(String::new());
        failed(&mut c, &t.path, genre("Jazz"));
        let fx = c.take_effects();
        assert_eq!(fx.ask_external.len(), 1);
        assert_eq!(fx.ask_external[0].1, t.subsong);
        assert!(fx.external.is_empty());
        assert!(!message(&c).starts_with("Cannot write tags"));
        c.external_declined(&fx.ask_external);
        assert!(message(&c).contains("can't be tagged"), "{}", message(&c));
        // Yes (or Store in the library): kept, shown at once, sent to the
        // library; the picture is not kept.
        c.store_external(fx.ask_external);
        let fx = c.take_effects();
        assert_eq!(fx.external.len(), 1);
        assert_eq!(fx.external[0].2["Genre"], ["Jazz"]);
        assert_eq!(first(&c).genre, "Jazz");
        assert!(
            message(&c).contains("stored in the library"),
            "{}",
            message(&c)
        );
        assert!(message(&c).contains("pictures"), "{}", message(&c));
        // Store in the library: no question; values add to those kept.
        c.set_when_unwritable(WhenUnwritable::Library);
        failed(
            &mut c,
            &t.path,
            vec![Edit::Set {
                name: "Mood".into(),
                values: vec!["Calm".into()],
            }],
        );
        let fx = c.take_effects();
        assert!(fx.ask_external.is_empty());
        let o = &fx.external[0].2;
        assert_eq!(o["Genre"], ["Jazz"]);
        assert_eq!(o["MOOD"], ["Calm"]);
        // Edits with nothing to keep (ratings) are reported.
        failed(
            &mut c,
            &t.path,
            vec![Edit::Stats {
                rating: Some(5),
                play_count: None,
            }],
        );
        assert!(c.take_effects().external.is_empty());
        assert!(
            message(&c).starts_with("Cannot write tags"),
            "{}",
            message(&c)
        );
    }

    /// Write external tags to files: a file that takes tags again gets them
    /// and they go; one that still cannot is reported and keeps them.
    #[test]
    fn external_tags_are_written_to_files_that_take_tags_again() {
        let (_com, gfx, mut c) = controller();
        let t = first(&c);
        c.set_when_unwritable(WhenUnwritable::Library);
        let mut o = Overlay::new();
        o.insert("Genre".into(), vec!["Jazz".into()]);
        o.insert("Comment".into(), Vec::new());
        c.external_loaded(vec![(t.path.clone(), 0, o)]);
        assert_eq!(first(&c).genre, "Jazz");
        {
            let p = c.m.active_playlist_mut().expect("playlist");
            p.click(0);
        }
        c.exec(&gfx, Cmd::ExportExternalTags);
        let fx = c.take_effects();
        assert_eq!(fx.tag_writes.len(), 1);
        let (path, edits) = &fx.tag_writes[0][0];
        assert_eq!(path, &t.path);
        assert!(edits.iter().any(
            |e| matches!(e, Edit::Set { name, values } if name == "Genre" && values == &["Jazz"])
        ));
        assert!(edits
            .iter()
            .any(|e| matches!(e, Edit::Remove { name } if name == "Comment")));
        // Still not writable: reported, kept.
        c.tags_written(
            vec![(t.path.clone(), Err("Access is denied".into()))],
            vec![(t.path.clone(), edits.clone())],
        );
        let fx = c.take_effects();
        assert!(fx.external.is_empty() && fx.ask_external.is_empty());
        assert!(message(&c).starts_with("Cannot write tags"));
        assert!(c.m.store.external().get(&t.path, 0).is_some());
        // Writable again: written, and the library forgets them.
        c.exec(&gfx, Cmd::ExportExternalTags);
        c.take_effects();
        let fresh = TrackInfo {
            genre: "Jazz".into(),
            ..t.clone()
        };
        c.tags_written(vec![(t.path.clone(), Ok(fresh))], Vec::new());
        let fx = c.take_effects();
        assert_eq!(fx.external.len(), 1);
        assert!(fx.external[0].2.is_empty());
        assert!(c.m.store.external().is_empty());
        assert_eq!(fx.tagged.len(), 1);
        // Nothing left to write or clear.
        c.exec(&gfx, Cmd::ExportExternalTags);
        assert!(c.take_effects().tag_writes.is_empty());
        assert!(message(&c).contains("no tags stored"), "{}", message(&c));
    }

    /// A field written to a file drops its external value; Clear external
    /// tags drops them all and reads the file again; moves carry them.
    #[test]
    fn writes_clears_and_moves_update_external_tags() {
        let (_com, gfx, mut c) = controller();
        let t = first(&c);
        let mut o = Overlay::new();
        o.insert("Genre".into(), vec!["Jazz".into()]);
        o.insert("Album".into(), vec!["Kept".into()]);
        c.external_loaded(vec![(t.path.clone(), 0, o)]);
        c.write_tags(vec![(t.path.clone(), genre("Soul"))]);
        c.take_effects();
        c.tags_written(
            vec![(
                t.path.clone(),
                Ok(TrackInfo {
                    genre: "Soul".into(),
                    ..t.clone()
                }),
            )],
            Vec::new(),
        );
        let fx = c.take_effects();
        assert_eq!(fx.external[0].2.keys().collect::<Vec<_>>(), ["Album"]);
        assert_eq!(first(&c).genre, "Soul");
        assert_eq!(first(&c).album, "Kept");
        // Moved by the organizer: the overlay follows.
        let new = "D:\\Moved\\file.flac".to_string();
        c.files_moved(&[(t.path.clone(), new.clone())]);
        assert!(c.m.store.external().get(&new, 0).is_some());
        assert!(c.m.store.external().get(&t.path, 0).is_none());
        // Clear: gone, the file is read again.
        {
            let p = c.m.active_playlist_mut().expect("playlist");
            p.click(0);
        }
        c.exec(&gfx, Cmd::ClearExternalTags);
        let fx = c.take_effects();
        assert_eq!(fx.external.len(), 1);
        assert!(fx.external[0].2.is_empty());
        assert_eq!(fx.refresh, vec![new]);
        assert!(c.m.store.external().is_empty());
        assert!(message(&c).contains("cleared"), "{}", message(&c));
    }

    /// CUE sheet tracks (no file of their own) take quick tags into the
    /// library under their own keys; with "Don't save" they are left out.
    #[test]
    fn cue_tracks_keep_quick_tags_in_the_library() {
        let (_com, gfx, mut c) = controller();
        let base = first(&c);
        let region = |n: u32| TrackInfo {
            path: "C:\\Music\\image.flac".into(),
            subsong: n,
            start_ms: u64::from(n) * 1000,
            title: format!("Region {n}"),
            ..base.clone()
        };
        let ids = [c.m.store.upsert(region(1)), c.m.store.upsert(region(2))];
        {
            let p = c.m.active_playlist_mut().expect("playlist");
            p.items[0] = ids[0];
            p.items[1] = ids[1];
            p.click(0);
            p.shift_click(1, false);
        }
        c.set_quick_tags(&[QuickTag {
            name: "Calm".into(),
            field: "Mood".into(),
            value: "Calm".into(),
            mode: QuickMode::Toggle,
        }]);
        c.set_when_unwritable(WhenUnwritable::Library);
        c.exec(&gfx, Cmd::QuickTag(0));
        let fx = c.take_effects();
        assert!(fx.quick_plans.is_empty());
        let keys: Vec<(&str, u32)> = fx
            .external
            .iter()
            .map(|(p, s, _)| (p.as_str(), *s))
            .collect();
        assert_eq!(
            keys,
            [("C:\\Music\\image.flac", 1), ("C:\\Music\\image.flac", 2)]
        );
        // Toggled again: every one has it, so it goes (an empty value).
        c.exec(&gfx, Cmd::QuickTag(0));
        let fx = c.take_effects();
        assert_eq!(fx.external.len(), 2);
        assert!(fx.external.iter().all(|(_, _, o)| o["MOOD"].is_empty()));
        // Don't save: left out, as in Faz 45.
        c.set_when_unwritable(WhenUnwritable::Never);
        c.exec(&gfx, Cmd::QuickTag(0));
        assert!(c.take_effects().external.is_empty());
        assert!(message(&c).contains("CUE"), "{}", message(&c));
    }
}

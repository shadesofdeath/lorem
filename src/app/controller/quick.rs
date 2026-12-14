//! Quick tag presets (Faz 45): Edit › Quick tags, the row and library tree
//! menus' Quick tag and the `tags.quick.N` shortcuts. A rating preset rates
//! the tracks at once; a field preset goes to the tag writer, which reads the
//! files' current values and plans the edits ([`quick_tags::plan`]); the plan
//! comes back to [`Controller::quick_planned`] and is written like any other
//! tag edit ([`Controller::write_tags`]: files that are playing wait, errors
//! are reported, the library and the playlists follow).

use super::tags::taggable;
use super::Controller;
use crate::app::quick_tags::{self, Target};
use crate::app::tagger::Batch;
use crate::config::settings::{QuickTag, WhenUnwritable, QUICK_TAGS_MAX};
use crate::library::track::TrackInfo;
use std::borrow::Borrow;

/// The presets of `[[tagging.quick]]` and their menu labels.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct QuickTags {
    pub presets: Vec<QuickTag>,
    pub labels: Vec<String>,
}

impl Controller {
    /// The presets from the settings (at start-up and when they change).
    pub fn set_quick_tags(&mut self, presets: &[QuickTag]) {
        let presets: Vec<QuickTag> = presets.iter().take(QUICK_TAGS_MAX).cloned().collect();
        self.quick.labels = presets
            .iter()
            .enumerate()
            .map(|(i, p)| match quick_tags::label(p) {
                l if l.is_empty() => crate::t!("quick_tags.unnamed", n = i + 1),
                l => l,
            })
            .collect();
        self.quick.presets = presets;
    }

    /// `Cmd::QuickTag`: preset `index` for the selected rows (the focused
    /// row without a selection).
    pub(super) fn quick_tag(&mut self, index: usize) {
        let tracks = self.command_selection();
        self.quick_tag_on(index, &tracks);
    }

    /// Preset `index` for `tracks` (also the library tree's answer).
    pub(super) fn quick_tag_on<T: Borrow<TrackInfo>>(&mut self, index: usize, tracks: &[T]) {
        let Some(p) = self.quick.presets.get(index).cloned() else {
            return;
        };
        let mut seen = std::collections::HashSet::new();
        let tracks: Vec<&TrackInfo> = tracks
            .iter()
            .map(Borrow::borrow)
            .filter(|t| !t.is_stream() && seen.insert(t.key().to_lowercase()))
            .collect();
        if tracks.is_empty() {
            return;
        }
        let Some(target) = quick_tags::target(&p) else {
            self.message(crate::t!(
                "quick_tags.invalid",
                name = quick_tags::label(&p),
                field = p.field.trim()
            ));
            return;
        };
        match target {
            Target::Rating(rating) => {
                let current: Vec<u8> = tracks.iter().map(|t| t.rating).collect();
                let rating = quick_tags::plan_rating(p.mode, rating, &current);
                self.rate_tracks(&tracks, rating);
            }
            Target::Field { .. } => {
                let Some(op) = quick_tags::op(&p) else {
                    return;
                };
                let (files, regions): (Vec<&TrackInfo>, Vec<&TrackInfo>) =
                    tracks.into_iter().partition(|t| taggable(t));
                if !regions.is_empty() {
                    self.quick_tag_regions(&op, &regions);
                }
                let paths: Vec<String> = files.iter().map(|t| t.path.clone()).collect();
                // Values the library keeps for the field count instead of the
                // file's (Faz 47).
                let known: crate::app::tagger::Known = files
                    .iter()
                    .filter_map(|t| {
                        let o = self.m.store.external().get(&t.path, 0)?;
                        Some((t.path.to_lowercase(), o.get(&op.field)?.clone()))
                    })
                    .collect();
                if !paths.is_empty() {
                    self.fx.quick_plans.push((op, paths, known));
                }
            }
        }
    }

    /// CUE sheet tracks have no tags of their own: with external tags (Faz 47)
    /// the preset goes to the library, planned from the values shown;
    /// otherwise they are left out.
    fn quick_tag_regions(&mut self, op: &quick_tags::QuickOp, regions: &[&TrackInfo]) {
        if self.ext.mode == WhenUnwritable::Never {
            self.message(crate::tn!(
                "quick_tags.regions_skipped",
                regions.len() as u64,
                count = regions.len()
            ));
            return;
        }
        let current: Vec<Vec<String>> = regions
            .iter()
            .map(|t| {
                let mut f = crate::app::tagedit::fields_from_info(t);
                if let Some(o) = self.m.store.external().get(&t.path, t.subsong) {
                    crate::library::external::apply_fields(&mut f, o);
                }
                quick_tags::values_in(&f, &op.field)
            })
            .collect();
        let items: Vec<super::external::Unwritable> = regions
            .iter()
            .zip(quick_tags::plan(op, &current))
            .filter_map(|(t, e)| Some((t.path.clone(), t.subsong, vec![e?])))
            .collect();
        if items.is_empty() {
            self.message(crate::t!("quick_tags.nothing").to_string());
            return;
        }
        self.unwritable(items);
    }

    /// The library rating of `tracks` (a rating preset): the tracks shown
    /// take it at once, the library keeps it.
    fn rate_tracks(&mut self, tracks: &[&TrackInfo], rating: u8) {
        let rating = rating.min(5);
        let mut keys = Vec::with_capacity(tracks.len());
        for t in tracks {
            keys.push(t.key());
            let shown = self
                .m
                .store
                .find(&t.path, t.subsong)
                .and_then(|id| self.m.store.get(id))
                .filter(|s| s.rating != rating)
                .map(|s| TrackInfo::clone(s));
            if let Some(mut s) = shown {
                s.rating = rating;
                self.m.store.upsert(s);
            }
        }
        self.fx.rated.push((keys, rating));
        self.u.invalidate_lists();
        self.m.forget_durations();
        self.redraw_all();
    }

    /// The tag writer planned a preset: the files that change are written;
    /// files whose tags could not be read are reported.
    pub fn quick_planned(&mut self, batch: Batch, errors: &[(String, String)]) {
        if let Some(msg) = super::tags::cannot_write(errors) {
            self.message(msg);
        }
        if batch.is_empty() {
            if !errors.is_empty() {
                return;
            }
            self.message(crate::t!("quick_tags.nothing").to_string());
            return;
        }
        self.write_tags(batch);
    }
}

#[cfg(test)]
mod tests {
    use crate::app::commands::Cmd;
    use crate::app::controller::Controller;
    use crate::app::model::{Model, PlayStatus};
    use crate::config::settings::{QuickMode, QuickTag};
    use crate::sys::com::ComGuard;
    use crate::sys::d2d::Gfx;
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

    fn select_first_two(c: &mut Controller) {
        let p = c.m.active_playlist_mut().expect("playlist");
        p.click(0);
        p.shift_click(1, false);
    }

    fn message(c: &Controller) -> Option<&str> {
        c.u.message.as_ref().map(|(m, _)| m.as_str())
    }

    #[test]
    fn field_presets_go_to_the_tag_writer_and_ratings_to_the_library() {
        let (_com, gfx, mut c) = controller();
        c.set_quick_tags(&crate::app::quick_tags::demo());
        assert_eq!(c.quick.labels[0], "Mood: Calm");
        select_first_two(&mut c);
        c.exec(&gfx, Cmd::QuickTag(0));
        let fx = c.take_effects();
        assert_eq!(fx.quick_plans.len(), 1);
        let (op, paths, _) = &fx.quick_plans[0];
        assert_eq!(op.field, "MOOD");
        assert_eq!(op.mode, QuickMode::Toggle);
        assert_eq!(paths.len(), 2);
        // Rating: 5 rates the two tracks, which show it at once.
        c.exec(&gfx, Cmd::QuickTag(2));
        let fx = c.take_effects();
        assert!(fx.quick_plans.is_empty());
        assert_eq!(fx.rated.len(), 1);
        assert_eq!(fx.rated[0].0.len(), 2);
        assert_eq!(fx.rated[0].1, 5);
        let rated = |c: &Controller, row: usize| {
            let p = c.m.active_playlist().expect("playlist");
            c.m.store.get(p.items[row]).map(|t| t.rating)
        };
        assert_eq!(rated(&c, 0), Some(5));
        assert_eq!(rated(&c, 1), Some(5));
        // A toggle preset clears a rating every track has.
        c.set_quick_tags(&[QuickTag {
            name: "Five".into(),
            field: "Rating".into(),
            value: "5".into(),
            mode: QuickMode::Toggle,
        }]);
        c.exec(&gfx, Cmd::QuickTag(0));
        let fx = c.take_effects();
        assert_eq!(fx.rated[0].1, 0);
        assert_eq!(rated(&c, 0), Some(0));
        // A preset that does not exist, or no selection: nothing.
        c.exec(&gfx, Cmd::QuickTag(7));
        assert!(c.take_effects().rated.is_empty());
    }

    #[test]
    fn a_preset_without_a_tag_field_is_reported() {
        let (_com, gfx, mut c) = controller();
        c.set_quick_tags(&[QuickTag {
            name: "Bad".into(),
            field: "LYRICS".into(),
            value: "x".into(),
            mode: QuickMode::Set,
        }]);
        select_first_two(&mut c);
        c.exec(&gfx, Cmd::QuickTag(0));
        let fx = c.take_effects();
        assert!(fx.quick_plans.is_empty());
        assert!(
            message(&c).is_some_and(|m| m.contains("Bad")),
            "{:?}",
            message(&c)
        );
    }

    #[test]
    fn an_empty_plan_says_so() {
        let (_com, _gfx, mut c) = controller();
        c.quick_planned(Vec::new(), &[]);
        assert!(c.take_effects().tag_writes.is_empty());
        assert!(
            message(&c).is_some_and(|m| m.contains("already")),
            "{:?}",
            message(&c)
        );
    }
}

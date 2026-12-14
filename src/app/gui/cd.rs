//! Audio CDs in the window (Faz 39): the drive list behind Playback › Play
//! audio CD and Library › Rip audio CD… (refreshed on `WM_DEVICECHANGE`),
//! reading a disc off the UI thread before it plays, the release chooser, the
//! Rip window and its files joining the library.
//!
//! `LOREM_MOCK_CD` (development and tests): one mock drive (the letter given,
//! `D` otherwise) with the demo disc, and canned MusicBrainz and AccurateRip
//! answers instead of the network; no real drive is listed or opened.

use super::{DialogResult, Gui, APP_DIALOG};
use crate::app::dialogs::cd_release::ReleaseDialog;
use crate::app::dialogs::rip::{RipChoices, RipDialog, Stage};
use crate::app::dialogs::{self as dlg};
use crate::app::ripper::{DiscRead, DiscReader, Lookup, Purpose};
use crate::cd::access::{CdAccess, Session};
use crate::cd::meta::DiscMeta;
use crate::library::track::TrackInfo;
use crate::net::http::Http;
use crate::net::limit::RateLimiter;
use crate::sys::window::{self, Event, WindowId};
use crate::sys::{cdrom, dialogs};
use crate::t;
use crate::tags::musicbrainz::DiscRelease;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The mock drive's letter when `LOREM_MOCK_CD` is set.
pub fn mock_letter() -> Option<char> {
    let v = std::env::var("LOREM_MOCK_CD").ok()?;
    Some(
        v.trim()
            .chars()
            .next()
            .filter(char::is_ascii_alphabetic)
            .map(|c| c.to_ascii_uppercase())
            .unwrap_or('D'),
    )
}

/// The drives: the system's, or the mock one.
pub fn access() -> CdAccess {
    match mock_letter() {
        Some(letter) => {
            use crate::cd::drive::{MockDisc, MockDrive, MockOpener};
            CdAccess::new(Box::new(MockOpener {
                drives: vec![MockDrive::new(letter, Some(MockDisc::demo()))],
            }))
        }
        None => CdAccess::system(),
    }
}

/// The canned network of the mock drive: the demo disc's releases, and a
/// disc AccurateRip does not know.
fn mock_http() -> Arc<dyn Http> {
    let http = crate::net::http::MockHttp::new();
    if let Some(letter) = mock_letter() {
        let a = access();
        if let Ok(s) = a.session(letter) {
            http.on(
                crate::art::musicbrainz::API_ROOT,
                200,
                &crate::cd::meta::demo_disc_json(&s.disc_id),
            );
        }
    }
    http.on(crate::cd::accuraterip::ROOT, 404, "");
    Arc::new(http)
}

#[derive(Default)]
pub(super) struct CdGlue {
    access: Option<Arc<CdAccess>>,
    reader: Option<DiscReader>,
    limiter: Option<Arc<RateLimiter>>,
    /// The mock drive's canned network.
    mock_http: Option<Arc<dyn Http>>,
    pub(super) rip: Option<RipDialog>,
    pub(super) chooser: Option<ReleaseDialog>,
    /// Drives being read to play.
    reading: Vec<char>,
    /// The disc last played: its drive, session and releases (for another
    /// choice).
    played: Option<(char, Arc<Session>, Vec<DiscRelease>)>,
}

impl CdGlue {
    /// The drives, set up at start (also for the engine).
    pub(super) fn new(access: Arc<CdAccess>, poster: Option<crate::sys::window::Poster>) -> CdGlue {
        CdGlue {
            access: Some(access),
            reader: Some(DiscReader::new(poster)),
            // The bulk tag editor's: one MusicBrainz budget for the session.
            limiter: Some(crate::app::bulk_mb::shared_limiter()),
            mock_http: mock_letter().map(|_| mock_http()),
            ..CdGlue::default()
        }
    }

    pub(super) fn windows(&self) -> [Option<WindowId>; 2] {
        [
            self.rip.as_ref().map(RipDialog::win),
            self.chooser.as_ref().map(ReleaseDialog::win),
        ]
    }
}

impl Gui {
    /// The CD drives' letters for the menus.
    pub(super) fn refresh_cd_drives(&mut self) {
        let drives = match mock_letter() {
            Some(l) => vec![l],
            None => cdrom::cd_drives(),
        };
        self.ctl.u.cd_drives = drives;
    }

    /// The client for CD lookups: the mock's canned one, else the window's.
    fn cd_http(&self) -> Option<Arc<dyn Http>> {
        match &self.cd.mock_http {
            Some(h) => Some(Arc::clone(h)),
            None => self.http.clone(),
        }
    }

    fn cd_lookup(&self) -> Option<Lookup> {
        if !self.settings.cd.musicbrainz {
            return None;
        }
        Some(Lookup {
            http: self.cd_http()?,
            limiter: self.cd.limiter.clone()?,
        })
    }

    /// `[cd]` changed: the drives' read offsets.
    pub(super) fn cd_settings_changed(&mut self) {
        if let Some(a) = &self.cd.access {
            a.set_offsets(self.settings.cd.offsets());
        }
    }

    /// A volume came or went (`WM_DEVICECHANGE`): the discs of its drives
    /// are read again when used, and the drive list is refreshed.
    pub(super) fn cd_volume_change(&mut self, change: cdrom::VolumeChange) {
        if let Some(a) = &self.cd.access {
            for letter in cdrom::mask_letters(change.drives) {
                a.forget(letter);
            }
        }
        if !change.media {
            self.refresh_cd_drives();
        }
    }

    /// Playback › Play audio CD: drive `index` of the list is read; its tracks
    /// play when it is ([`Self::cd_events`]).
    pub(super) fn play_cd(&mut self, index: u8) {
        let Some(&letter) = self.ctl.u.cd_drives.get(usize::from(index)) else {
            return;
        };
        let (Some(access), Some(reader)) = (&self.cd.access, &self.cd.reader) else {
            return;
        };
        if self.cd.reading.contains(&letter) {
            return;
        }
        self.cd.reading.push(letter);
        reader.read(Arc::clone(access), letter, Purpose::Play, self.cd_lookup());
        self.ctl
            .message(t!("cd.reading", drive = format!("{letter}:")));
    }

    /// Library › Rip audio CD…: the Rip window for drive `index`, which
    /// reads the disc. A window that is ripping comes to the front.
    pub(super) fn rip_cd(&mut self, index: u8) {
        let Some(&letter) = self.ctl.u.cd_drives.get(usize::from(index)) else {
            return;
        };
        if let Some(w) = &self.cd.rip {
            if w.stage() == Stage::Running {
                w.activate();
                return;
            }
        }
        if let Some(w) = self.cd.rip.take() {
            w.win().destroy();
        }
        let Some(access) = self.cd.access.clone() else {
            return;
        };
        let folder = self.default_rip_folder();
        let choices =
            RipChoices::from_settings(&self.settings.cd, &folder, self.settings.cd.read_offset);
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        let poster = (!self.closing).then(|| self.main.poster());
        self.cd.rip = RipDialog::open(self.main, &env, letter, choices, poster);
        if self.cd.rip.is_some() {
            if let Some(reader) = &self.cd.reader {
                reader.read(access, letter, Purpose::Rip, self.cd_lookup());
            }
        }
    }

    /// Where rips go without `cd.folder`: the first library folder, else the
    /// user's Music folder.
    fn default_rip_folder(&self) -> String {
        if let Some(f) = self.settings.library.folders.first() {
            return f.clone();
        }
        std::env::var("USERPROFILE")
            .map(|p| Path::new(&p).join("Music").to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// `APP_CD`: discs read, and the rip's progress.
    pub(super) fn cd_events(&mut self) {
        let reads = self
            .cd
            .reader
            .as_ref()
            .map(DiscReader::take)
            .unwrap_or_default();
        for read in reads {
            match read.purpose {
                Purpose::Play => self.cd_play_read(read),
                Purpose::Rip => {
                    let offset = match (&read.session, &self.cd.access) {
                        (Ok(s), Some(a)) => a.offset(s),
                        _ => self.settings.cd.read_offset,
                    };
                    let env = dlg::Env {
                        gfx: &self.gfx,
                        t: &self.ctl.u.t,
                        software: self.software,
                    };
                    if let Some(w) = self.cd.rip.as_mut().filter(|w| w.letter() == read.letter) {
                        w.set_disc(&env, read.session, read.releases, offset);
                    }
                }
            }
        }
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        let files = self.cd.rip.as_mut().and_then(|w| w.poll(&env));
        if let Some(files) = files {
            self.rip_finished(&files);
        }
        self.apply();
    }

    fn cd_play_read(&mut self, read: DiscRead) {
        self.cd.reading.retain(|l| *l != read.letter);
        let drive = format!("{}:", read.letter);
        let session = match read.session {
            Ok(s) => s,
            Err(e) => {
                self.ctl
                    .message(t!("cd.play_failed", drive = drive, error = e));
                return;
            }
        };
        let releases = match read.releases {
            Ok(r) => r,
            Err(e) => {
                self.ctl.message(t!("cd.lookup_failed", error = e));
                Vec::new()
            }
        };
        let meta = match releases.first() {
            Some(r) => DiscMeta::from_disc_release(&session.toc, r),
            None => DiscMeta::from_cd_text(&session.toc, &session.cd_text),
        };
        let tracks = disc_tracks(&meta, &session);
        self.ctl.play_cd(&self.gfx, tracks);
        if releases.len() > 1 {
            self.open_cd_releases(Purpose::Play, read.letter, releases.clone(), 0);
        }
        self.cd.played = Some((read.letter, session, releases));
    }

    fn open_cd_releases(
        &mut self,
        purpose: Purpose,
        letter: char,
        releases: Vec<DiscRelease>,
        selected: usize,
    ) {
        if let Some(w) = self.cd.chooser.take() {
            w.win().destroy();
        }
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        // The Rip window owns its chooser; the main window the other one.
        let owner = match (purpose, &self.cd.rip) {
            (Purpose::Rip, Some(w)) => w.win(),
            _ => self.main,
        };
        self.cd.chooser = ReleaseDialog::open(owner, &env, purpose, letter, releases, selected);
    }

    /// A rip ended: its files join the library (a rip outside the library's
    /// folders adds the rip's folder, as the organizer does).
    fn rip_finished(&mut self, files: &[PathBuf]) {
        let Some(first) = files.first() else {
            return;
        };
        self.ctl.message(crate::tn!("cd.ripped", files.len()));
        let Some(lib) = &self.library else {
            return;
        };
        if self.in_library_folder(first) {
            lib.rescan();
        } else {
            let folder = self.settings.cd.folder.trim();
            let root = if folder.is_empty() {
                first.parent().map(Path::to_path_buf)
            } else {
                Some(PathBuf::from(folder))
            };
            if let Some(root) = root {
                lib.add_folder(&root);
            }
        }
    }

    /// The CD dialogs' actions.
    pub(super) fn cd_action(&mut self, from: WindowId, a: dlg::Action) {
        match a {
            dlg::Action::RipBrowse => {
                let tx = self.dialog_tx.clone();
                let main = self.main;
                let title = t!("dialog.rip.browse_title");
                window::defer(Box::new(move || {
                    let dir = dialogs::pick_folder(Some(from), title).ok().flatten()?;
                    tx.send(DialogResult::RipFolder(dir)).ok()?;
                    Some((
                        main,
                        Event::App {
                            msg: APP_DIALOG,
                            wparam: 0,
                            lparam: 0,
                        },
                    ))
                }));
            }
            dlg::Action::RipStart(choices) => self.rip_start(&choices),
            dlg::Action::CdReleases => {
                let picked = self.cd.rip.as_ref().map(|w| {
                    let (r, sel) = w.releases();
                    (w.letter(), r.to_vec(), sel.unwrap_or(0))
                });
                if let Some((letter, releases, sel)) = picked {
                    self.open_cd_releases(Purpose::Rip, letter, releases, sel);
                }
            }
            dlg::Action::CdRelease {
                purpose,
                letter,
                index,
            } => match purpose {
                Purpose::Rip => {
                    let env = dlg::Env {
                        gfx: &self.gfx,
                        t: &self.ctl.u.t,
                        software: self.software,
                    };
                    if let Some(w) = self.cd.rip.as_mut().filter(|w| w.letter() == letter) {
                        w.set_release(&env, index);
                    }
                }
                Purpose::Play => {
                    let Some((l, session, releases)) = &self.cd.played else {
                        return;
                    };
                    if *l != letter {
                        return;
                    }
                    if let Some(r) = releases.get(index) {
                        let meta = DiscMeta::from_disc_release(&session.toc, r);
                        let tracks = disc_tracks(&meta, session);
                        self.ctl.cd_names(tracks);
                    }
                }
            },
            _ => {}
        }
    }

    /// Rip › Rip: the choices go to `[cd]` (the offset under the drive's
    /// model when it is not the default), playback from that drive stops,
    /// then the rip starts.
    fn rip_start(&mut self, choices: &RipChoices) {
        let Some(w) = &self.cd.rip else {
            return;
        };
        let letter = w.letter();
        let model = w.model().unwrap_or_default();
        let cd = &mut self.settings.cd;
        cd.format = choices.codec.key().to_string();
        cd.quality = choices.quality;
        cd.folder = choices.folder.trim().to_string();
        cd.naming = choices.naming.clone();
        cd.secure = choices.secure;
        cd.c2 = choices.c2;
        cd.accuraterip = choices.accuraterip;
        cd.write_log = choices.write_log;
        let key = if model.trim().is_empty() {
            format!("{letter}:")
        } else {
            model.trim().to_string()
        };
        let known = cd.offsets().for_drive(letter, &model);
        if known != choices.offset {
            cd.drive_offsets.retain(|e| {
                crate::cd::access::parse_entry(e).is_none_or(|(k, _)| !k.eq_ignore_ascii_case(&key))
            });
            cd.drive_offsets
                .push(crate::cd::access::format_entry(&key, choices.offset));
        }
        self.cd_settings_changed();
        self.save_settings_now();
        // The drive cannot play and rip at once.
        let playing_here = self.ctl.m.now.as_ref().is_some_and(|n| {
            crate::cd::uri::parse(&n.info.path).is_some_and(|u| u.drive == letter)
        });
        if playing_here {
            self.ctl.exec(&self.gfx, crate::app::commands::Cmd::Stop);
        }
        let http = self.cd_http();
        let cover = self.settings.art.online;
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        if let Some(w) = self.cd.rip.as_mut() {
            w.begin(&env, http, cover);
        }
    }

    /// Browse… chose `dir`.
    pub(super) fn rip_folder(&mut self, dir: &Path) {
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        if let Some(w) = self.cd.rip.as_mut() {
            w.set_folder(&env, dir);
        }
    }
}

/// The playlist items of `session`'s audio tracks named by `meta`.
fn disc_tracks(meta: &DiscMeta, session: &Session) -> Vec<TrackInfo> {
    session
        .toc
        .audio_tracks()
        .map(|t| meta.track_info(session, t.number))
        .collect()
}

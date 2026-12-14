//! File › Backup… and Restore… (Faz 37) in the window: the file pickers, the
//! work on background threads (archive, checks, unpacking), the restore
//! window, and the outcome in the status bar. See `config::backup`.
//!
//! A full restore is not applied in the running Lorem: the open library,
//! playlists and settings would all have to be swapped under it. It is staged
//! instead, then Lorem exits as usual (saving what it has, which becomes the
//! `.before-restore` copies) and starts again (`app::request_relaunch`); the
//! new instance applies it before reading anything.

use super::{DialogResult, Gui, APP_DIALOG};
use crate::app::dialogs::restore::{RestoreDialog, RestoreMode};
use crate::app::dialogs::{self as dlg};
use crate::config::backup::{self, Backup, BackupError, Created, EXTENSION};
use crate::library::db::backup::MergeReport;
use crate::sys::{dialogs, time};
use crate::{log_error, t, tn};
use std::path::PathBuf;

/// What the backup and restore steps report back (on the UI thread).
#[derive(Debug)]
pub(super) enum BackupDone {
    /// Backup… › the file to write.
    SaveTo(PathBuf),
    Saved(Result<Created, BackupError>),
    /// Restore… › the backup chosen.
    Chosen(PathBuf),
    /// It was read and checked.
    Read(Result<Backup, BackupError>),
    /// Full restore: staged for the next start.
    Staged(Result<(), BackupError>),
    /// Ratings and statistics only: the backup's library unpacked.
    Extracted(Result<PathBuf, BackupError>),
}

fn filters() -> [(&'static str, &'static str); 2] {
    [
        (t!("backup.filter"), "*.lorembackup"),
        (t!("main.filter_all"), "*.*"),
    ]
}

impl Gui {
    /// Sends `f`'s result back to the window from another thread.
    fn backup_sender(&self) -> impl Fn(BackupDone) + Send + 'static {
        let tx = self.dialog_tx.clone();
        let poster = self.main.poster();
        move |done| {
            if tx.send(DialogResult::Backup(done)).is_ok() {
                poster.post(APP_DIALOG, 0, 0);
            }
        }
    }

    /// Runs `work` on a thread of its own; its result comes back as a
    /// [`BackupDone`]. One at a time.
    fn backup_work(&mut self, work: impl FnOnce() -> BackupDone + Send + 'static) {
        self.backup_busy = true;
        let send = self.backup_sender();
        let spawned = std::thread::Builder::new()
            .name("backup".into())
            .spawn(move || send(work()));
        if let Err(e) = spawned {
            log_error!("backup thread: {e}");
            self.backup_busy = false;
            self.ctl.message(t!("backup.failed", error = e));
        }
    }

    fn backup_free(&mut self) -> bool {
        if self.backup_busy {
            self.ctl.message(t!("backup.busy"));
        }
        !self.backup_busy
    }

    /// File › Backup…: everything saved, then the save picker.
    pub(super) fn backup(&mut self) {
        if !self.backup_free() {
            return;
        }
        if self.paths.is_none() {
            self.ctl.message(t!("prefs.advanced.no_data_folder"));
            return;
        }
        let name = backup::default_file_name(&time::local_now());
        let title = t!("backup.save_title");
        self.run_dialog(move |owner| {
            match dialogs::save_file(Some(owner), title, &filters(), &name, EXTENSION) {
                Ok(Some((path, _))) => Some(DialogResult::Backup(BackupDone::SaveTo(path))),
                Ok(None) => None,
                Err(e) => {
                    log_error!("backup dialog: {e}");
                    None
                }
            }
        });
    }

    /// File › Restore…: the open picker; the file is read on a thread.
    pub(super) fn restore(&mut self) {
        if !self.backup_free() {
            return;
        }
        if self.paths.is_none() {
            self.ctl.message(t!("prefs.advanced.no_data_folder"));
            return;
        }
        if let Some(w) = &self.restore_dlg {
            w.activate();
            return;
        }
        let title = t!("backup.open_title");
        self.run_dialog(move |owner| {
            match dialogs::open_files(Some(owner), title, &filters(), false) {
                Ok(paths) => paths
                    .into_iter()
                    .next()
                    .map(|p| DialogResult::Backup(BackupDone::Chosen(p))),
                Err(e) => {
                    log_error!("restore dialog: {e}");
                    None
                }
            }
        });
    }

    pub(super) fn backup_done(&mut self, done: BackupDone) {
        let Some(paths) = self.paths.clone() else {
            return;
        };
        match done {
            BackupDone::SaveTo(dest) => {
                if !self.backup_free() {
                    return;
                }
                // What is on screen goes into the backup.
                self.ctl.save_playlists(true);
                self.save_state();
                self.save_settings();
                self.save_positions();
                self.ctl.message(t!("backup.working"));
                self.backup_work(move || {
                    BackupDone::Saved(backup::create(&paths, &dest, &time::local_now()))
                });
            }
            BackupDone::Saved(r) => {
                self.backup_busy = false;
                self.ctl.message(match r {
                    Ok(c) => {
                        let name = c.path.file_name().unwrap_or_default().to_string_lossy();
                        tn!("backup.done", c.files, name = name)
                    }
                    Err(e) => {
                        log_error!("backup: {e:?}");
                        t!("backup.failed", error = e.message())
                    }
                });
            }
            BackupDone::Chosen(path) => {
                if !self.backup_free() {
                    return;
                }
                self.ctl.message(t!("backup.reading"));
                self.backup_work(move || BackupDone::Read(backup::open(&path)));
            }
            BackupDone::Read(r) => {
                self.backup_busy = false;
                match r {
                    Ok(_) if self.restore_dlg.is_some() => {
                        if let Some(w) = &self.restore_dlg {
                            w.activate();
                        }
                    }
                    Ok(b) => {
                        let env = dlg::Env {
                            gfx: &self.gfx,
                            t: &self.ctl.u.t,
                            software: self.software,
                        };
                        self.restore_dlg = RestoreDialog::open(self.main, &env, b);
                    }
                    Err(e) => {
                        log_error!("restore: {e:?}");
                        self.ctl.message(e.message());
                    }
                }
            }
            BackupDone::Staged(r) => {
                self.backup_busy = false;
                match r {
                    Ok(()) => {
                        // Exit as usual; the next start finishes the restore.
                        crate::app::request_relaunch();
                        self.main.destroy();
                    }
                    Err(e) => {
                        log_error!("restore: {e:?}");
                        self.ctl
                            .message(t!("backup.restore_failed", error = e.message()));
                    }
                }
            }
            BackupDone::Extracted(r) => {
                self.backup_busy = false;
                match (r, &self.library) {
                    (Ok(path), Some(lib)) => lib.merge_user_data(path),
                    (Ok(path), None) => {
                        let _ = std::fs::remove_file(path);
                        self.ctl.message(t!("backup.no_library_open"));
                    }
                    (Err(e), _) => {
                        log_error!("restore: {e:?}");
                        self.ctl
                            .message(t!("backup.merge_failed", error = e.message()));
                    }
                }
            }
        }
    }

    /// The restore window's choice.
    pub(super) fn restore_chosen(&mut self, b: Backup, mode: RestoreMode) {
        let Some(paths) = self.paths.clone() else {
            return;
        };
        if !self.backup_free() {
            return;
        }
        self.ctl.message(t!("backup.restoring"));
        match mode {
            RestoreMode::Full => {
                self.backup_work(move || BackupDone::Staged(backup::stage_full(&paths, &b)));
            }
            RestoreMode::StatsOnly => {
                if self.library.is_none() {
                    self.ctl.message(t!("backup.no_library_open"));
                    return;
                }
                self.backup_work(move || {
                    BackupDone::Extracted(backup::extract_library(&paths, &b))
                });
            }
        }
    }

    /// Ratings and statistics only finished in the library: the count, and
    /// fresh statistics for every track shown.
    pub(super) fn merged(&mut self, r: Result<MergeReport, String>) {
        match r {
            Ok(report) => {
                self.ctl.message(tn!(
                    "backup.merged",
                    report.matched,
                    count = report.in_backup
                ));
                if let Some(lib) = &self.library {
                    let keys: Vec<String> = self.ctl.m.store.iter().map(|t| t.key()).collect();
                    lib.request_stats(keys);
                }
            }
            Err(e) => {
                log_error!("restore merge: {e}");
                self.ctl.message(t!("backup.merge_failed", error = e));
            }
        }
    }
}

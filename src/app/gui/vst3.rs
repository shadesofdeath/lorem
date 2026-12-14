//! VST3 effect plugins (Faz 38) in the window: the plugin host
//! (`audio::vst3::Host`, normal runs only), the chain's plugin stages for the
//! engine, the DSP Manager's plugin rows, Configure… (the plugin's editor or the
//! generic parameter window), Preferences › DSP › VST3 and the status messages.
//!
//! Nothing here calls a plugin: the host thread does, and its answers come back
//! as [`HostEvent`]s through `APP_DIALOG`.

use super::prefs_glue::PrefsDone;
use super::{DialogResult, Gui, APP_DIALOG};
use crate::app::dialogs::dsp_manager::{DspState, PluginEntry};
use crate::app::dialogs::prefs_vst3::{Blocked, Vst3Data};
use crate::app::dialogs::vst3_params::Vst3Params;
use crate::app::dialogs::{self as dlg, PrefsCmd};
use crate::audio::dsp::chain::Effect;
use crate::audio::vst3::scan::{self as vst3_scan, SystemLoader};
use crate::audio::vst3::{EditorRequest, Host, HostEvent, PluginRef, Status, Tuid};
use crate::sys::dialogs;
use crate::{log_error, t};
use std::path::PathBuf;
use std::sync::Arc;

impl Gui {
    /// Starts the plugin host with its files in `<data>\vst3`: the blacklist
    /// takes what a crash left, the plugin list comes from the cache; nothing
    /// is loaded.
    pub(super) fn start_vst3(&mut self, dir: PathBuf) {
        let tx = self.dialog_tx.clone();
        let poster = self.main.poster();
        let events = Box::new(move |e: HostEvent| {
            if tx.send(DialogResult::Vst3(e)).is_ok() {
                poster.post(APP_DIALOG, 0, 0);
            }
        });
        self.vst3 = Host::start(dir, Arc::new(SystemLoader), events);
        let fresh = self
            .vst3
            .as_ref()
            .map(|h| h.catalog().fresh)
            .unwrap_or_default();
        if !fresh.is_empty() {
            self.ctl
                .message(t!("vst3.blocked_at_start", name = fresh.join(", ")));
        }
    }

    /// Stops the plugin host after the engine (which gives its instances back
    /// when it stops): states are saved, editors closed, plugins unloaded.
    pub(super) fn end_vst3(&mut self) {
        if let Some(mut h) = self.vst3.take() {
            self.ctl.player = crate::app::player::Player::new(None);
            h.shutdown();
        }
    }

    /// The main window is closing: the editor windows go first.
    pub(super) fn close_vst3_editors(&self) {
        if let Some(h) = &self.vst3 {
            h.close_editors();
        }
    }

    /// The chain's plugins for the engine: their slots and switches. The host
    /// keeps the switched-on ones loaded and closes the others once idle.
    pub(super) fn plugin_refs(&self) -> Vec<PluginRef> {
        let Some(h) = &self.vst3 else {
            return Vec::new();
        };
        let d = &self.settings.dsp;
        let refs: Vec<PluginRef> = d
            .plugins()
            .into_iter()
            .map(|id| PluginRef {
                id,
                on: d.is_enabled(Effect::Vst3(id)),
                slot: h.slot(id),
            })
            .collect();
        h.keep(refs.iter().filter(|r| r.on).map(|r| r.id).collect());
        refs
    }

    /// The chain's plugins that cannot run (blocked, missing, failed,
    /// bypassed; all of them without a host): they pass the audio through and
    /// do not shape the sound (the bit-perfect line).
    pub(super) fn idle_plugins(&self) -> Vec<Tuid> {
        let plugins = self.settings.dsp.plugins();
        let Some(h) = &self.vst3 else {
            return plugins;
        };
        plugins
            .into_iter()
            .filter(|id| {
                !matches!(
                    h.status(id),
                    Status::Idle | Status::Loading | Status::Ready { .. }
                )
            })
            .collect()
    }

    /// What the DSP Manager shows: the settings, the scanned plugins and the
    /// chain's plugins with their states.
    pub(super) fn dsp_state(&self) -> DspState {
        let mut s = DspState::from_settings(&self.settings.dsp);
        s.plugins = self.plugin_entries();
        s
    }

    fn plugin_entries(&self) -> Vec<PluginEntry> {
        let Some(h) = &self.vst3 else {
            return Vec::new();
        };
        let cat = h.catalog();
        let mut out: Vec<PluginEntry> = cat
            .plugins
            .iter()
            .map(|p| PluginEntry {
                id: p.id,
                name: p.name.clone(),
                vendor: p.vendor.clone(),
                addable: true,
                status: h.status(&p.id),
            })
            .collect();
        for id in self.settings.dsp.plugins() {
            if out.iter().any(|e| e.id == id) {
                continue;
            }
            let (name, vendor) = cat.name_of(&id).unwrap_or_default();
            out.push(PluginEntry {
                id,
                name,
                vendor,
                addable: false,
                status: h.status(&id),
            });
        }
        out
    }

    /// The DSP Manager, Preferences › DSP › VST3 and the bit-perfect line show
    /// the host's news.
    fn refresh_vst3_windows(&mut self) {
        let state = self.dsp_state();
        if let Some(w) = self.dsp_dlg.as_mut() {
            w.set_state(state);
        }
        self.refresh_vst3_page();
        let bit_perfect = self.ctl.m.bit_perfect_text(self.dsp_shapes_sound());
        if let Some(w) = &mut self.prefs {
            w.set_bit_perfect(bit_perfect);
        }
    }

    /// Preferences › DSP › VST3: the folders, the blacklist and what was found.
    pub(super) fn refresh_vst3_page(&mut self) {
        let data = self.vst3_data();
        if let Some(w) = self.prefs.as_mut() {
            w.set_vst3(data);
        }
    }

    fn vst3_data(&self) -> Vst3Data {
        let d = &self.settings.dsp;
        let cat = self.vst3.as_ref().map(Host::catalog).unwrap_or_default();
        Vst3Data {
            folders: d.vst3_folders.clone(),
            system: d.vst3_system_folder,
            system_path: vst3_scan::system_folder()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            blocked: cat
                .blacklist
                .iter()
                .map(|b| Blocked {
                    key: b.key.clone(),
                    name: b.name.clone(),
                    path: b.path.clone(),
                    stage: b.stage.clone(),
                    when: b.when,
                })
                .collect(),
            found: cat
                .plugins
                .iter()
                .map(|p| (p.name.clone(), p.vendor.clone()))
                .collect(),
            problems: cat.problems.len(),
            scanning: cat.scanning,
            last_scan: cat
                .last_scan
                .map(|r| (r.loaded, r.cached, r.failed, r.skipped)),
        }
    }

    /// The folders a scan looks in: the user's, then the common one when on.
    fn vst3_folders(&self) -> Vec<PathBuf> {
        let d = &self.settings.dsp;
        let mut v: Vec<PathBuf> = d
            .vst3_folders
            .iter()
            .filter(|f| !f.trim().is_empty())
            .map(PathBuf::from)
            .collect();
        if d.vst3_system_folder {
            v.extend(vst3_scan::system_folder());
        }
        v
    }

    fn vst3_scan(&mut self) {
        let folders = self.vst3_folders();
        if let Some(h) = &self.vst3 {
            h.scan(folders);
        }
        self.refresh_vst3_page();
    }

    /// DSP Manager › Configure… on a plugin: its editor (on the host thread),
    /// or the generic parameter window when it has none.
    pub(super) fn configure_plugin(&mut self, id: Tuid) {
        if let Some(w) = self.vst3_params.as_ref().filter(|w| w.id == id) {
            w.activate();
            return;
        }
        let Some(h) = &self.vst3 else {
            return;
        };
        let title = h
            .catalog()
            .name_of(&id)
            .map(|n| n.0)
            .unwrap_or_else(|| t!("dsp_manager.vst3_plugin").to_string());
        let t = &self.ctl.u.t;
        h.open_editor(
            id,
            EditorRequest {
                owner: self.main.raw(),
                title,
                dark: t.dark,
                caption: Some(t.caption),
                scale: self.main.scale(),
            },
        );
    }

    /// The generic window set a parameter.
    pub(super) fn set_plugin_param(&mut self, id: Tuid, param: u32, value: f64) {
        if let Some(h) = &self.vst3 {
            h.set_param(id, param, value);
        }
    }

    /// The generic parameter window closed: the plugin's state is saved.
    pub(super) fn vst3_params_closed(&mut self) {
        if let (Some(w), Some(h)) = (self.vst3_params.take(), &self.vst3) {
            h.params_closed(w.id);
        }
    }

    /// The editor windows' title bars follow the theme.
    pub(super) fn retheme_vst3(&mut self) {
        if let Some(h) = &self.vst3 {
            let t = &self.ctl.u.t;
            h.set_theme(t.dark, Some(t.caption));
        }
    }

    /// What the host reported.
    pub(super) fn vst3_event(&mut self, e: HostEvent) {
        match e {
            HostEvent::Catalog | HostEvent::Status(_) | HostEvent::EditorClosed(_) => {
                self.refresh_vst3_windows();
            }
            HostEvent::Failed { id, name, reason } => {
                // Out of the chain; the audio goes on without it.
                let d = &mut self.settings.dsp;
                let mut effects = d.effects();
                let before = effects.len();
                effects.retain(|e| *e != Effect::Vst3(id));
                if effects.len() != before {
                    d.set_effects(&effects);
                    self.settings_dirty = true;
                    self.push_dsp();
                    self.sync_dsp_windows(None);
                }
                if self.vst3_params.as_ref().is_some_and(|w| w.id == id) {
                    if let Some(w) = &self.vst3_params {
                        w.win().destroy();
                    }
                }
                self.ctl
                    .message(t!("vst3.failed", name = name, reason = reason));
                self.refresh_vst3_windows();
            }
            HostEvent::NoEditor { id, name, params } => {
                if let Some(w) = self.vst3_params.as_mut().filter(|w| w.id == id) {
                    w.set_rows(params);
                    w.activate();
                    return;
                }
                // One generic window at a time: another plugin's closes.
                if let Some(w) = self.vst3_params.take() {
                    if let Some(h) = &self.vst3 {
                        h.params_closed(w.id);
                    }
                    w.win().destroy();
                }
                if self.closing {
                    return;
                }
                let env = dlg::Env {
                    gfx: &self.gfx,
                    t: &self.ctl.u.t,
                    software: self.software,
                };
                self.vst3_params = Vst3Params::open(self.main, &env, id, &name, params);
            }
            HostEvent::Params { id, params } => {
                if let Some(w) = self.vst3_params.as_mut().filter(|w| w.id == id) {
                    w.set_rows(params);
                }
            }
            HostEvent::ParamChanged {
                id,
                param,
                value,
                text,
            } => {
                if let Some(w) = self.vst3_params.as_mut().filter(|w| w.id == id) {
                    w.changed(param, value, &text);
                }
            }
            HostEvent::Scanned(r) => {
                let found = self.vst3.as_ref().map_or(0, |h| h.catalog().plugins.len());
                self.ctl
                    .message(t!("vst3.scanned", found = found, failed = r.failed));
                self.refresh_vst3_windows();
            }
        }
    }

    /// Preferences › DSP › VST3: the controls that act at once.
    pub(super) fn vst3_command(&mut self, c: PrefsCmd) {
        match c {
            PrefsCmd::Vst3AddFolder => {
                self.prefs_dialog_vst3();
            }
            PrefsCmd::Vst3RemoveFolder(i) => {
                if i < self.settings.dsp.vst3_folders.len() {
                    self.settings.dsp.vst3_folders.remove(i);
                    self.save_settings_now();
                    self.vst3_scan();
                }
            }
            PrefsCmd::Vst3SystemFolder(on) => {
                self.settings.dsp.vst3_system_folder = on;
                self.save_settings_now();
                self.vst3_scan();
            }
            PrefsCmd::Vst3Scan => self.vst3_scan(),
            PrefsCmd::Vst3Unblock(key) => {
                if let Some(h) = &self.vst3 {
                    h.unblock(key);
                }
                // A module taken off the list is read again.
                self.vst3_scan();
            }
            _ => {}
        }
        self.refresh_vst3_page();
    }

    /// Add folder…: a folder picker owned by the Preferences window.
    fn prefs_dialog_vst3(&self) {
        let title = t!("prefs.vst3.pick_title");
        self.prefs_dialog(
            move |owner| match dialogs::pick_folder(Some(owner), title) {
                Ok(Some(dir)) => Some(PrefsDone::Vst3Folder(dir)),
                Ok(None) => None,
                Err(e) => {
                    log_error!("VST3 folder picker: {e}");
                    None
                }
            },
        );
    }

    /// Add folder… answered: the folder joins the list and is scanned.
    pub(super) fn vst3_folder_added(&mut self, dir: PathBuf) {
        let text = dir.display().to_string();
        let d = &mut self.settings.dsp;
        if !d.vst3_folders.iter().any(|f| f.eq_ignore_ascii_case(&text)) {
            d.vst3_folders.push(text);
            self.save_settings_now();
        }
        self.vst3_scan();
    }
}

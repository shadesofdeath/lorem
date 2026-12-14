//! Window-layer side of plugins (Faz 30): starts the runtime
//! (`crate::plugins`) from `[plugins]` — the custom command runner, the hook
//! dispatcher and the plugin processes — hands it the controller's events
//! and command runs, answers the processes' requests, reports launches that
//! failed in the status bar and keeps Preferences › Plugins current. Normal
//! runs only: the demo fixture and the snapshots start no program.

use super::Gui;
use crate::app::controller::PluginEffects;
use crate::app::plugins::{plan_error_text, problems_notice, run_failed_text, APP_PLUGINS};
use crate::config::settings::Settings;
use crate::plugins::{validate, HookDispatcher, Origin, PluginHost, RunEvent, Runner, Wake};
use crate::sys::window::{Event, WindowId};
use crate::{log_debug, log_error, log_info};
use std::collections::HashSet;

/// Refreshes the process states while Preferences › Plugins is shown (the
/// host does not wake the window for them).
const TIMER_PLUGINS: usize = 25;
const STATUS_MS: u32 = 1000;

/// The plugin runtime of the window.
#[derive(Default)]
pub(super) struct Plugins {
    /// A normal run: the runtime is started.
    on: bool,
    runner: Option<Runner>,
    hooks: Option<HookDispatcher>,
    host: Option<PluginHost>,
    /// Hooks whose failure the status bar told (once each until the
    /// configuration changes: a hook runs often).
    hook_failed: HashSet<usize>,
}

/// Posts `APP_PLUGINS` (from a runtime thread).
fn wake(main: WindowId) -> Wake {
    let poster = main.poster();
    Box::new(move || {
        poster.post(APP_PLUGINS, 0, 0);
    })
}

fn log_run(e: &RunEvent) {
    let who = |o: &Origin| match o {
        Origin::Command(name) => format!("custom command {name}"),
        Origin::Hook { index, event } => format!("hook {index} ({event})"),
        Origin::Direct => "program".to_string(),
    };
    match e {
        // Hooks run often: starts and exits are debug lines.
        RunEvent::Started {
            origin,
            program,
            pid,
        } => log_debug!("{}: started {program} (pid {pid})", who(origin)),
        RunEvent::Failed {
            origin,
            program,
            error,
        } => log_error!("{}: {program} could not start: {error}", who(origin)),
        RunEvent::Exited {
            origin,
            program,
            pid,
            code,
        } => log_debug!("{}: {program} (pid {pid}) exited ({code:?})", who(origin)),
    }
}

impl Gui {
    /// Starts the runtime from the settings (normal runs) and tells the
    /// status bar when entries cannot run.
    pub(super) fn start_plugins(&mut self) {
        let p = &self.settings.plugins;
        self.plugins.on = true;
        self.plugins.runner = Some(Runner::new(Some(wake(self.main))));
        self.plugins.hooks = Some(HookDispatcher::new(&p.hook, Some(wake(self.main))));
        self.plugins.host = Some(PluginHost::start(&p.process, Some(wake(self.main))));
        log_info!(
            "plugins: {} custom command(s), {} hook(s), {} plugin process(es)",
            p.command.len(),
            p.hook.len(),
            p.process.len()
        );
        self.plugins_to_controller();
        self.plugin_problems_notice();
    }

    /// The custom commands for the menus; events while hooks or plugin
    /// processes may want them.
    fn plugins_to_controller(&mut self) {
        let p = &self.settings.plugins;
        let events = self.plugins.on
            && (self.plugins.hooks.as_ref().is_some_and(|h| !h.is_empty())
                || p.process.iter().any(|x| x.enabled));
        self.ctl.set_plugins(p.command.clone(), events);
    }

    /// Entries that cannot run: a status bar notice, unless another message
    /// (a settings warning) is showing.
    fn plugin_problems_notice(&mut self) {
        if self.ctl.u.message.is_some() {
            return;
        }
        if let Some(text) = problems_notice(crate::i18n::lang(), &validate(&self.settings.plugins))
        {
            self.ctl.message(text);
        }
    }

    /// `config.toml` changed `[plugins]` (Preferences only shows it): new
    /// hooks and commands at once; the plugin processes start again only
    /// when their entries changed (the old ones are stopped in the
    /// background).
    pub(super) fn plugins_reloaded(&mut self, old: &Settings) {
        if self.plugins.on {
            let p = &self.settings.plugins;
            if p.hook != old.plugins.hook {
                self.plugins.hooks = Some(HookDispatcher::new(&p.hook, Some(wake(self.main))));
            }
            if p.process != old.plugins.process {
                // Dropping the host stops its plugins without waiting.
                self.plugins.host = None;
                self.plugins.host = Some(PluginHost::start(&p.process, Some(wake(self.main))));
            }
            self.plugins.hook_failed.clear();
        }
        self.plugins_to_controller();
        self.plugin_problems_notice();
        self.refresh_plugin_page();
    }

    /// `APP_PLUGINS` and the status timer; `None` for every other event.
    pub(super) fn plugin_event(&mut self, ev: &Event) -> Option<Option<isize>> {
        match ev {
            Event::App {
                msg: APP_PLUGINS, ..
            } => {
                self.drain_plugins();
                Some(Some(0))
            }
            Event::Timer(TIMER_PLUGINS) => {
                self.refresh_plugin_page();
                Some(Some(0))
            }
            _ => None,
        }
    }

    /// Launch outcomes and requests waiting in the runtime.
    fn drain_plugins(&mut self) {
        let lang = crate::i18n::lang();
        let mut said = Vec::new();
        if let Some(r) = &self.plugins.runner {
            for e in r.take() {
                log_run(&e);
                said.extend(run_failed_text(lang, &e));
            }
        }
        if let Some(h) = &self.plugins.hooks {
            for e in h.take() {
                log_run(&e);
                if let RunEvent::Failed {
                    origin: Origin::Hook { index, .. },
                    ..
                } = &e
                {
                    if self.plugins.hook_failed.insert(*index) {
                        said.extend(run_failed_text(lang, &e));
                    }
                }
            }
        }
        let requests = self
            .plugins
            .host
            .as_ref()
            .map(PluginHost::take_commands)
            .unwrap_or_default();
        for c in requests {
            let result = self.ctl.plugin_request(&self.gfx, &c.plugin, &c.command);
            if let Err(e) = &result {
                log_info!("plugin {}: {:?} refused: {e}", c.plugin, c.command);
            }
            if let Some(h) = &self.plugins.host {
                h.reply(&c.plugin, c.id, result);
            }
        }
        // The latest one stays in the status bar.
        if let Some(text) = said.pop() {
            self.ctl.message(text);
        }
        self.refresh_plugin_page();
    }

    /// Hands an input's events and custom commands to the runtime; true when
    /// the status bar got a message (`apply` runs again for it).
    pub(super) fn deliver_plugins(&mut self, fx: PluginEffects) -> bool {
        for e in fx.events {
            if let Some(h) = &self.plugins.host {
                h.broadcast(&e);
            }
            if let Some(h) = &self.plugins.hooks {
                h.emit(e);
            }
        }
        let mut said = None;
        for run in fx.runs {
            let Some(c) = self.settings.plugins.command.get(run.index) else {
                continue;
            };
            let Some(r) = &self.plugins.runner else {
                log_info!("custom command {}: not started (demo)", c.name.trim());
                continue;
            };
            match r.run_command(c, &run.tracks) {
                Ok(n) => log_info!("custom command {}: {n} launch(es)", c.name.trim()),
                Err(e) => said = Some(plan_error_text(crate::i18n::lang(), c.name.trim(), &e)),
            }
        }
        match said {
            Some(text) => {
                self.ctl.message(text);
                true
            }
            None => false,
        }
    }

    /// Preferences › Plugins: the settings file and the processes' states
    /// (the configuration comes with the settings); the status timer runs
    /// while Preferences is open and plugin processes are configured.
    pub(super) fn refresh_plugin_page(&mut self) {
        let status = self
            .plugins
            .host
            .as_ref()
            .map(PluginHost::status)
            .unwrap_or_default();
        let path = self
            .paths
            .as_ref()
            .map(|p| p.config_file().display().to_string());
        let Some(w) = self.prefs.as_mut() else {
            self.main.kill_timer(TIMER_PLUGINS);
            return;
        };
        if let Some(path) = path {
            w.set_config_path(&path);
        }
        let watch = !status.is_empty();
        w.set_plugin_status(status);
        if watch {
            self.main.set_timer(TIMER_PLUGINS, STATUS_MS);
        } else {
            self.main.kill_timer(TIMER_PLUGINS);
        }
    }

    /// Exit: the plugin processes are told to stop and given a moment;
    /// hooks and commands already started go on by themselves.
    pub(super) fn end_plugins(&mut self) {
        self.main.kill_timer(TIMER_PLUGINS);
        if let Some(h) = self.plugins.host.take() {
            h.shutdown();
        }
        self.plugins.hooks = None;
        self.plugins.runner = None;
        self.plugins.on = false;
    }
}

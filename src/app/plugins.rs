//! Plugins in the interface (Faz 30): the texts the status bar and
//! Preferences › Plugins show for the plugin runtime's data. The runtime
//! (`crate::plugins`) keeps English texts for the log and for the messages
//! plugin processes read; what the user reads is worded here, in the
//! language given (the interface language, §18, except in tests, which check
//! both). Spellings from `config.toml` (`each`, `show_in`, event names) are
//! quoted as written.

use crate::i18n::{self, Lang};
use crate::plugins::host::MAX_RESTARTS;
use crate::plugins::{
    CommandConfig, CommandMode, HookConfig, Issue, Origin, PlanError, PluginState, PluginStatus,
    PluginsConfig, Problem, ProcessConfig, RunEvent, ShowIn,
};
use crate::util::text::format_thousands;
use std::fmt::Display;

/// `WM_APP` message of the plugin runtime: plugin processes sent requests,
/// a custom command or a hook started or failed.
pub const APP_PLUGINS: u32 = 25;

/// The text of `key` in `lang`.
pub fn text(lang: Lang, key: &'static str) -> String {
    i18n::text_in(lang, key).to_string()
}

/// The text of `key` in `lang` with its `{name}`s filled in.
pub fn fill(lang: Lang, key: &'static str, args: &[(&str, &dyn Display)]) -> String {
    i18n::format(i18n::text_in(lang, key), args)
}

/// A configuration problem.
pub fn issue_text(lang: Lang, issue: &Issue) -> String {
    match issue {
        Issue::MissingName => text(lang, "plugins.issue.missing_name"),
        Issue::DuplicateName => text(lang, "plugins.issue.duplicate_name"),
        Issue::MissingProgram => text(lang, "plugins.issue.missing_program"),
        Issue::MissingEvent => text(lang, "plugins.issue.missing_event"),
        Issue::UnknownEvent(v) => fill(lang, "plugins.issue.unknown_event", &[("value", v)]),
        Issue::UnknownMode(v) => fill(lang, "plugins.issue.unknown_mode", &[("value", v)]),
        Issue::UnknownConsole(v) => fill(lang, "plugins.issue.unknown_console", &[("value", v)]),
        Issue::UnknownPlace(v) => fill(lang, "plugins.issue.unknown_place", &[("value", v)]),
        Issue::TrackArgsIgnored => text(lang, "plugins.issue.track_args_ignored"),
        Issue::NotShown => text(lang, "plugins.issue.not_shown"),
    }
}

/// `Error: …` (the entry does not run) or `Warning: …`.
pub fn problem_text(lang: Lang, p: &Problem) -> String {
    let issue = issue_text(lang, &p.issue);
    let key = if p.is_error() {
        "plugins.error"
    } else {
        "plugins.warning"
    };
    fill(lang, key, &[("text", &issue)])
}

/// Why custom command `name` did not start (status bar).
pub fn plan_error_text(lang: Lang, name: &str, e: &PlanError) -> String {
    match e {
        PlanError::Disabled => fill(lang, "plugins.run_disabled", &[("name", &name)]),
        PlanError::Invalid(issue) => fill(
            lang,
            "plugins.run_invalid",
            &[("name", &name), ("problem", &issue_text(lang, issue))],
        ),
        PlanError::NoTracks => fill(lang, "plugins.run_no_tracks", &[("name", &name)]),
        PlanError::TooManyTracks { count, max } => fill(
            lang,
            "plugins.run_too_many",
            &[
                ("name", &name),
                ("count", &format_thousands(*count as u64)),
                ("max", max),
            ],
        ),
    }
}

/// More tracks than a custom command takes (the controller's limit, before
/// the runtime plans anything).
pub fn too_many_tracks_text(lang: Lang, name: &str, count: usize, max: usize) -> String {
    fill(
        lang,
        "plugins.run_too_many_tracks",
        &[
            ("name", &name),
            ("count", &format_thousands(count as u64)),
            ("max", &format_thousands(max as u64)),
        ],
    )
}

/// The status bar text for a launch that failed (`None` for the other
/// outcomes: a start is silent, and an exit code is only logged — many
/// programs end with a code other than 0 after doing their work).
pub fn run_failed_text(lang: Lang, e: &RunEvent) -> Option<String> {
    let RunEvent::Failed {
        origin,
        program,
        error,
    } = e
    else {
        return None;
    };
    Some(match origin {
        Origin::Command(name) => fill(
            lang,
            "plugins.run_failed",
            &[("name", name), ("error", error)],
        ),
        Origin::Hook { event, .. } => fill(
            lang,
            "plugins.hook_failed",
            &[
                ("event", event),
                ("program", &file_name(program)),
                ("error", error),
            ],
        ),
        Origin::Direct => fill(
            lang,
            "plugins.run_failed",
            &[("name", &file_name(program)), ("error", error)],
        ),
    })
}

/// A plugin process's request to show `text` in the status bar.
pub fn status_message(lang: Lang, plugin: &str, text: &str) -> String {
    fill(
        lang,
        "plugins.status_message",
        &[("plugin", &plugin), ("text", &text)],
    )
}

/// The file name of a configured program (`C:\Tools\tag.exe` → `tag.exe`).
pub fn file_name(program: &str) -> &str {
    let p = program.trim();
    p.rsplit(['\\', '/']).next().unwrap_or(p)
}

/// A plugin process's state: `Running (PID 4312)`, `Restarting (attempt 2
/// of 3)`, `Failed`, …
pub fn state_text(lang: Lang, s: &PluginStatus) -> String {
    match s.state {
        PluginState::Disabled => text(lang, "plugins.state.disabled"),
        PluginState::Starting => text(lang, "plugins.state.starting"),
        PluginState::Running => match s.pid {
            Some(pid) => fill(lang, "plugins.state.running_pid", &[("pid", &pid)]),
            None => text(lang, "plugins.state.running"),
        },
        PluginState::Restarting => fill(
            lang,
            "plugins.state.restarting",
            &[
                ("n", &s.restarts.saturating_add(1).min(MAX_RESTARTS)),
                ("max", &MAX_RESTARTS),
            ],
        ),
        PluginState::Exited => text(lang, "plugins.state.exited"),
        PluginState::Failed => text(lang, "plugins.state.failed"),
        PluginState::Stopped => text(lang, "plugins.state.stopped"),
    }
}

/// The menus a custom command is in (`Playlist rows, Playback menu`); an
/// unknown `show_in` value as written.
pub fn places_text(lang: Lang, c: &CommandConfig) -> String {
    let names: Vec<String> = c
        .show_in
        .iter()
        .map(|p| match p {
            ShowIn::Row => text(lang, "prefs.plugins.place_row"),
            ShowIn::Tree => text(lang, "prefs.plugins.place_tree"),
            ShowIn::Playback => text(lang, "prefs.plugins.place_playback"),
            ShowIn::Other(s) => format!("\"{s}\""),
        })
        .collect();
    names.join(", ")
}

/// The status bar notice for a `[plugins]` section with problems that stop
/// entries (`None` when every entry can run).
pub fn problems_notice(lang: Lang, problems: &[Problem]) -> Option<String> {
    let n = problems.iter().filter(|p| p.is_error()).count();
    (n > 0).then(|| {
        i18n::format(
            i18n::plural_in(lang, "plugins.problems", n as u64),
            &[("n", &n)],
        )
    })
}

/// The settings file path the snapshots show (a placeholder user).
pub const DEMO_CONFIG_PATH: &str = r"C:\Users\example\AppData\Roaming\Lorem\config.toml";

/// The `[plugins]` section of the snapshots (`--plugins`, Preferences ›
/// Plugins): three custom commands (one switched off), a hook and a hook
/// with an unknown event, and a plugin process for every state of
/// [`demo_status`]. Placeholder programs: nothing is started.
pub fn demo_config() -> PluginsConfig {
    let command =
        |name: &str, program: &str, mode: CommandMode, show_in: Vec<ShowIn>| CommandConfig {
            name: name.into(),
            program: program.into(),
            track_args: vec!["%path%".into()],
            mode,
            show_in,
            ..CommandConfig::default()
        };
    let hook = |event: &str, program: &str| HookConfig {
        event: event.into(),
        program: program.into(),
        args: vec!["%artist% - %title%".into()],
        ..HookConfig::default()
    };
    let process = |name: &str| ProcessConfig {
        name: name.into(),
        program: format!(r"C:\Tools\{name}.exe"),
        ..ProcessConfig::default()
    };
    PluginsConfig {
        command: vec![
            command(
                "Edit tags",
                r"C:\Tools\tageditor.exe",
                CommandMode::All,
                vec![ShowIn::Row, ShowIn::Tree],
            ),
            command(
                "Open in audio editor",
                r"C:\Tools\audioeditor.exe",
                CommandMode::Each,
                vec![ShowIn::Row, ShowIn::Playback],
            ),
            CommandConfig {
                enabled: false,
                ..command(
                    "Normalize loudness",
                    r"C:\Tools\loudness.exe",
                    CommandMode::Each,
                    vec![ShowIn::Row],
                )
            },
        ],
        hook: vec![
            hook("track_started", r"C:\Tools\notify.exe"),
            hook("track_begun", r"C:\Tools\log.exe"),
        ],
        process: vec![
            process("scrobbler"),
            process("lights"),
            process("stats"),
            process("lyrics-sync"),
            process("remote"),
            ProcessConfig {
                enabled: false,
                ..process("backup")
            },
            process("old-remote"),
        ],
    }
}

/// A status for every state, for [`demo_config`]'s plugin processes.
pub fn demo_status() -> Vec<PluginStatus> {
    let status = |name: &str, state: PluginState, pid: Option<u32>, restarts: u32, error: &str| {
        PluginStatus {
            name: name.into(),
            state,
            pid,
            restarts,
            last_error: (!error.is_empty()).then(|| error.to_string()),
        }
    };
    vec![
        status("scrobbler", PluginState::Running, Some(4312), 0, ""),
        status(
            "lights",
            PluginState::Restarting,
            None,
            1,
            "exited with code 3: bridge not found",
        ),
        status("stats", PluginState::Starting, None, 0, ""),
        status("lyrics-sync", PluginState::Exited, None, 0, ""),
        status(
            "remote",
            PluginState::Failed,
            None,
            3,
            "exited with code 1: port 8080 is in use",
        ),
        status("backup", PluginState::Disabled, None, 0, ""),
        status("old-remote", PluginState::Stopped, None, 0, ""),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::Section;

    fn status(state: PluginState, pid: Option<u32>, restarts: u32) -> PluginStatus {
        PluginStatus {
            name: "p".into(),
            state,
            pid,
            restarts,
            last_error: None,
        }
    }

    #[test]
    fn texts_in_english_and_turkish() {
        let unknown = Problem {
            section: Section::Hook,
            index: 0,
            name: "lunch_break".into(),
            issue: Issue::UnknownEvent("lunch_break".into()),
        };
        let unused = Problem {
            section: Section::Command,
            index: 1,
            name: "Copy".into(),
            issue: Issue::TrackArgsIgnored,
        };
        let en = Lang::En;
        assert_eq!(
            problem_text(en, &unknown),
            "Error: unknown event \"lunch_break\""
        );
        assert_eq!(
            problem_text(en, &unused),
            "Warning: track_args are not used with mode \"none\""
        );
        assert_eq!(
            state_text(en, &status(PluginState::Running, Some(4312), 0)),
            "Running (PID 4312)"
        );
        assert_eq!(
            state_text(en, &status(PluginState::Restarting, None, 1)),
            "Restarting (attempt 2 of 3)"
        );
        assert_eq!(
            plan_error_text(
                en,
                "Tag editor",
                &PlanError::TooManyTracks {
                    count: 1500,
                    max: 100
                }
            ),
            "Tag editor: 1,500 tracks selected; it starts at most 100 programs at once"
        );
        assert_eq!(
            too_many_tracks_text(en, "Tag editor", 150_000, 1000),
            "Tag editor: 150,000 tracks; a custom command takes at most 1,000"
        );
        assert_eq!(
            status_message(en, "scrobbler", "3 plays sent"),
            "scrobbler: 3 plays sent"
        );
        let tr = Lang::Tr;
        assert_eq!(
            problem_text(tr, &unknown),
            "Hata: bilinmeyen olay \"lunch_break\""
        );
        assert_eq!(
            problem_text(tr, &unused),
            "Uyarı: mode \"none\" ile track_args kullanılmaz"
        );
        assert_eq!(
            state_text(tr, &status(PluginState::Failed, None, 3)),
            "Başarısız"
        );
        assert_eq!(
            state_text(tr, &status(PluginState::Restarting, None, 0)),
            "Yeniden başlatılıyor (1/3. deneme)"
        );
        assert_eq!(
            plan_error_text(tr, "Etiket", &PlanError::NoTracks),
            "Etiket: parça yok"
        );
    }

    #[test]
    fn problems_notice_counts_errors_only() {
        let p = |issue: Issue| Problem {
            section: Section::Command,
            index: 0,
            name: "A".into(),
            issue,
        };
        assert_eq!(problems_notice(Lang::En, &[p(Issue::NotShown)]), None);
        assert_eq!(
            problems_notice(Lang::En, &[p(Issue::MissingProgram), p(Issue::NotShown)]).as_deref(),
            Some("Plugins: 1 problem in config.toml; see Preferences › Plugins")
        );
        assert_eq!(
            problems_notice(Lang::Tr, &[p(Issue::MissingProgram), p(Issue::MissingName)])
                .as_deref(),
            Some("Eklentiler: config.toml dosyasında 2 sorun var; bkz. Tercihler › Eklentiler")
        );
    }

    /// Every issue and state has a text of its own in both languages.
    #[test]
    fn every_issue_and_state_is_worded() {
        let issues = [
            Issue::MissingName,
            Issue::DuplicateName,
            Issue::MissingProgram,
            Issue::MissingEvent,
            Issue::UnknownEvent("x".into()),
            Issue::UnknownMode("x".into()),
            Issue::UnknownConsole("x".into()),
            Issue::UnknownPlace("x".into()),
            Issue::TrackArgsIgnored,
            Issue::NotShown,
        ];
        let states = [
            PluginState::Disabled,
            PluginState::Starting,
            PluginState::Running,
            PluginState::Restarting,
            PluginState::Exited,
            PluginState::Failed,
            PluginState::Stopped,
        ];
        for lang in [Lang::En, Lang::Tr] {
            let mut seen = std::collections::HashSet::new();
            for i in &issues {
                let t = issue_text(lang, i);
                assert!(!t.starts_with("plugins."), "{lang:?} {i:?}");
                assert!(seen.insert(t), "{lang:?} {i:?}");
            }
            for s in states {
                let t = state_text(lang, &status(s, None, 0));
                assert!(!t.starts_with("plugins."), "{lang:?} {s:?}");
                assert!(seen.insert(t), "{lang:?} {s:?}");
            }
        }
    }

    /// The keys this file and the Plugins page name (plain literals, which
    /// the i18n key test does not see) exist in both languages.
    #[test]
    fn plugin_keys_exist() {
        let mut n = 0;
        for src in [
            include_str!("plugins.rs"),
            include_str!("dialogs/prefs_plugins.rs"),
        ] {
            for prefix in ["\"plugins.", "\"prefs.plugins."] {
                for part in src.split(prefix).skip(1) {
                    let Some(rest) = part.split('"').next() else {
                        continue;
                    };
                    let plain = rest
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || "._".contains(c));
                    // `include_str!("plugins.rs")` above is a file, not a key.
                    if rest.is_empty() || !plain || rest == "rs" {
                        continue;
                    }
                    let key = format!("{}{rest}", &prefix[1..]);
                    let key: &'static str = Box::leak(key.into_boxed_str());
                    let one: &'static str = Box::leak(format!("{key}.one").into_boxed_str());
                    for lang in [Lang::En, Lang::Tr] {
                        let found =
                            i18n::text_in(lang, key) != key || i18n::text_in(lang, one) != one;
                        assert!(found, "{key} missing ({lang:?})");
                    }
                    n += 1;
                }
            }
        }
        assert!(n >= 30, "{n} keys");
    }

    #[test]
    fn failed_launches_are_worded_and_the_rest_is_silent() {
        let failed = RunEvent::Failed {
            origin: Origin::Hook {
                index: 0,
                event: crate::plugins::EventKind::TrackStarted,
            },
            program: r"C:\Tools\notify.exe".into(),
            error: "The system cannot find the file specified. (os error 2)".into(),
        };
        assert_eq!(
            run_failed_text(Lang::En, &failed).as_deref(),
            Some(
                "The track_started hook could not start notify.exe: The system cannot find \
                 the file specified. (os error 2)"
            )
        );
        let failed = RunEvent::Failed {
            origin: Origin::Command("Tag editor".into()),
            program: "tag.exe".into(),
            error: "access denied".into(),
        };
        assert_eq!(
            run_failed_text(Lang::Tr, &failed).as_deref(),
            Some("Tag editor başlatılamadı: access denied")
        );
        let exited = RunEvent::Exited {
            origin: Origin::Command("Tag editor".into()),
            program: "tag.exe".into(),
            pid: 7,
            code: Some(1),
        };
        assert_eq!(run_failed_text(Lang::En, &exited), None);
        assert_eq!(file_name(" C:/x/y.exe "), "y.exe");
        assert_eq!(file_name("y.exe"), "y.exe");
    }

    /// The snapshots' configuration: valid commands and a valid hook, one
    /// unknown event, and a status for every process in every state.
    #[test]
    fn the_demo_has_a_problem_and_every_state() {
        let cfg = demo_config();
        let problems = crate::plugins::validate(&cfg);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(problems[0].issue, Issue::UnknownEvent("track_begun".into()));
        let status = demo_status();
        assert_eq!(status.len(), cfg.process.len());
        for (s, p) in status.iter().zip(&cfg.process) {
            assert_eq!(s.name, p.name);
            assert_eq!(s.state == PluginState::Disabled, !p.enabled);
        }
        let states: std::collections::HashSet<PluginState> =
            status.iter().map(|s| s.state).collect();
        assert_eq!(states.len(), 7);
        assert!(cfg.command[0].plan(&[]).is_err(), "a command needs tracks");
    }

    #[test]
    fn places_are_named() {
        let c = CommandConfig {
            show_in: vec![
                ShowIn::Row,
                ShowIn::Playback,
                ShowIn::Other("toolbar".into()),
            ],
            ..CommandConfig::default()
        };
        assert_eq!(
            places_text(Lang::En, &c),
            "Playlist rows, Playback menu, \"toolbar\""
        );
        assert_eq!(
            places_text(Lang::Tr, &c),
            "Çalma listesi satırları, Çalma menüsü, \"toolbar\""
        );
    }
}

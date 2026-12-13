//! Plugins (user request): the public API the way the application uses it —
//! the `[plugins]` section read from `config.toml` text, validated and
//! planned into processes, the protocol helpers, and the runtime objects
//! with nothing configured. Nothing here starts a process.

use lorem::library::track::TrackInfo;
use lorem::plugins::protocol::{self, Rejected};
use lorem::plugins::{
    validate, CommandMode, ConsoleMode, Event, EventKind, HookDispatcher, Issue, PlanError,
    PlayState, PluginHost, PluginsConfig, Request, Runner, Section, ShowIn, TrackFields,
};
use serde::Deserialize;
use serde_json::Value;

/// The part of `config.toml` the plugins read.
#[derive(Deserialize)]
struct ConfigFile {
    #[serde(default)]
    plugins: PluginsConfig,
}

const CONFIG: &str = r#"
[[plugins.command]]
name = "Open folder"
program = 'C:\Windows\explorer.exe'
args = "%folder%"
show_in = ["row", "tree"]

[[plugins.command]]
name = "Tag editor"
program = 'C:\Tools\tageditor.exe'
args = ["--album", "%album%", "[%date%]"]
track_args = ["%path%"]
mode = "all"
console = "visible"

[[plugins.hook]]
event = "track_started"
program = 'C:\Tools\notify.exe'
args = ["%artist% - %title%"]

[[plugins.hook]]
event = "lunch_break"
program = 'C:\Tools\notify.exe'

[[plugins.process]]
name = "scrobbler"
program = 'C:\Tools\scrobbler.exe'
"#;

fn config() -> PluginsConfig {
    toml::from_str::<ConfigFile>(CONFIG).unwrap().plugins
}

fn track(path: &str, title: &str) -> TrackFields {
    TrackFields::from_track(&TrackInfo {
        path: path.into(),
        title: title.into(),
        artist: "Northern Static".into(),
        album: "Low Tide Radio".into(),
        ..TrackInfo::default()
    })
}

#[test]
fn config_is_read_and_validated() {
    let cfg = config();
    assert_eq!(cfg.command.len(), 2);
    assert_eq!(cfg.command[0].args, ["%folder%"]);
    assert!(cfg.command[0].shows_in(&ShowIn::Tree));
    assert!(!cfg.command[0].shows_in(&ShowIn::Playback));
    assert_eq!(cfg.command[1].mode, CommandMode::All);
    assert_eq!(cfg.command[1].console, ConsoleMode::Visible);
    assert_eq!(cfg.hook[0].event_kind(), Some(EventKind::TrackStarted));
    assert!(cfg.process[0].enabled && cfg.process[0].restart);

    let problems = validate(&cfg);
    assert_eq!(problems.len(), 1, "{problems:?}");
    let p = &problems[0];
    assert_eq!((p.section, p.index), (Section::Hook, 1));
    assert_eq!(p.issue, Issue::UnknownEvent("lunch_break".into()));
    assert!(p.is_error());
    assert_eq!(
        p.to_string(),
        "plugins.hook[1] \"lunch_break\": unknown event \"lunch_break\""
    );
    // An empty section is fine.
    assert!(validate(&PluginsConfig::default()).is_empty());
}

#[test]
fn commands_are_planned_from_the_selection() {
    let cfg = config();
    let tracks = [
        track(
            r"D:\Music\Low Tide Radio\01 Harbour Lights.flac",
            "Harbour Lights",
        ),
        track(r"D:\Music\Low Tide Radio\02 Undertow.flac", "Undertow"),
    ];

    let each = cfg.command[0].plan(&tracks).unwrap();
    assert_eq!(each.len(), 2);
    for l in &each {
        assert_eq!(l.program, r"C:\Windows\explorer.exe");
        assert_eq!(l.args, [r"D:\Music\Low Tide Radio"]);
        assert!(!l.visible);
    }

    let all = cfg.command[1].plan(&tracks).unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(
        all[0].args,
        [
            "--album",
            "Low Tide Radio",
            // `[%date%]` with no date: one empty argument, never dropped.
            "",
            r"D:\Music\Low Tide Radio\01 Harbour Lights.flac",
            r"D:\Music\Low Tide Radio\02 Undertow.flac",
        ]
    );
    assert!(all[0].visible);

    assert!(matches!(cfg.command[0].plan(&[]), Err(PlanError::NoTracks)));
}

#[test]
fn protocol_helpers() {
    assert_eq!(
        protocol::parse_line(
            br#"{"type":"command","id":4,"command":"seek","args":{"position_ms":61000}}"#
        ),
        Ok(Some((4, Request::Seek { position_ms: 61000 })))
    );
    assert_eq!(
        protocol::parse_line(br#"{"type":"command","id":5,"command":"dance"}"#),
        Err(Rejected {
            id: Some(5),
            message: "unknown command \"dance\"".into()
        })
    );

    let started = Event::track(EventKind::TrackStarted, track(r"D:\a.flac", "Señor"));
    let line = protocol::encode_event(&started);
    assert!(line.is_ascii() && line.ends_with('\n'), "{line}");
    let v: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(v["type"], "event");
    assert_eq!(v["event"], "track_started");
    assert_eq!(v["track"]["title"], "Señor");

    let state: Value = serde_json::from_str(&protocol::encode_event(&Event::state(
        PlayState::Paused,
        1500,
    )))
    .unwrap();
    assert_eq!(state["state"], "paused");
    assert_eq!(state["position_ms"], 1500);

    let now = protocol::now_playing_data(Some(&track(r"D:\a.flac", "A")), 42);
    assert_eq!(now["track"]["artist"], "Northern Static");
    assert_eq!(now["position_ms"], 42);
    assert_eq!(protocol::now_playing_data(None, 0), Value::Null);
    let state = protocol::state_data(PlayState::Playing, 7, -2.904);
    assert_eq!(state["volume_db"], -2.9);
}

#[test]
fn nothing_configured_costs_nothing() {
    let runner = Runner::new(None);
    assert!(runner.take().is_empty());

    let hooks = HookDispatcher::new(&[], None);
    assert!(hooks.is_empty());
    hooks.emit(Event::new(EventKind::Stopped));
    assert!(hooks.take().is_empty());

    let host = PluginHost::start(&[], None);
    host.broadcast(&Event::new(EventKind::LibraryUpdated));
    host.reply("scrobbler", 1, Ok(Value::Null));
    assert!(host.take_commands().is_empty());
    assert!(host.status().is_empty());
    host.shutdown();
}

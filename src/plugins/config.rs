//! The `[plugins]` section of `config.toml`: custom commands, event hooks and
//! plugin processes, as plain serde structs, and their validation.
//!
//! ```toml
//! [[plugins.command]]
//! name = "Open in tag editor"
//! program = 'C:\Tools\TagEditor\tageditor.exe'
//! args = ["--batch"]
//! track_args = ["%path%"]
//! mode = "all"                 # each | all | none
//! working_dir = '%folder%'     # optional; a format string like the arguments
//! console = "hidden"           # hidden | visible
//! show_in = ["row", "tree"]    # row | tree | playback
//! enabled = true
//!
//! [[plugins.hook]]
//! event = "track_started"
//! program = 'C:\Tools\notify.exe'
//! args = ["Now playing", "%artist% – %title%"]
//!
//! [[plugins.process]]
//! name = "scrobbler"
//! program = 'C:\Tools\py\python.exe'
//! args = ['C:\Tools\scrobbler.py']
//! restart = true
//! ```
//!
//! Loading is lenient: a missing key takes its default, a single string is
//! accepted where a list is expected (`args = "%path%"` is one argument), and
//! an unknown spelling of `mode`, `console`, `show_in` or `event` is kept as
//! written (so saving the settings does not lose it) and reported by
//! [`validate`] instead of failing the whole section. Validation never
//! touches the disk; a missing program shows up when it is started.

use std::collections::HashSet;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::event::EventKind;

/// Declares a closed set of spellings plus `Other(String)` for any other text:
/// the enum, `ALL`, `as_str`, `parse` (surrounding spaces and ASCII case
/// ignored), `is_known`, `Display` and serde impls (any string deserializes).
macro_rules! choice {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $( $(#[$vmeta:meta])* $variant:ident = $key:literal, )+
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
        pub enum $name {
            $( $(#[$vmeta])* $variant, )+
            /// A spelling this version does not know, kept as written.
            Other(String),
        }

        impl $name {
            /// The known values, in schema order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The spelling in `config.toml`.
            pub fn as_str(&self) -> &str {
                match self {
                    $($name::$variant => $key,)+
                    $name::Other(s) => s,
                }
            }

            /// Parses a spelling; surrounding spaces and ASCII case are
            /// ignored, unknown text becomes `Other` as written.
            pub fn parse(s: &str) -> $name {
                let t = s.trim();
                $(
                    if t.eq_ignore_ascii_case($key) {
                        return $name::$variant;
                    }
                )+
                $name::Other(s.to_string())
            }

            /// Not `Other`.
            pub fn is_known(&self) -> bool {
                !matches!(self, $name::Other(_))
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<$name, D::Error> {
                let s = String::deserialize(d)?;
                Ok($name::parse(&s))
            }
        }
    };
}

choice! {
    /// `mode` of a custom command: how the selected tracks become processes.
    pub enum CommandMode {
        /// One process per selected track: `args` then `track_args`, both
        /// expanded with that track.
        #[default]
        Each = "each",
        /// One process for the whole selection: `args` expanded with the fields
        /// all selected tracks share, then `track_args` once per track.
        All = "all",
        /// One process without track context (`track_args` unused).
        None = "none",
    }
}

choice! {
    /// `console` of a command or hook.
    pub enum ConsoleMode {
        /// No console window (`CREATE_NO_WINDOW`); standard streams go nowhere.
        #[default]
        Hidden = "hidden",
        /// A console window of its own, showing the program's output.
        Visible = "visible",
    }
}

choice! {
    /// `show_in`: the menus a custom command appears in.
    pub enum ShowIn {
        /// The playlist row context menu (the selected rows).
        #[default]
        Row = "row",
        /// The library tree context menu (the tracks under the node).
        Tree = "tree",
        /// The Playback menu (the playing track).
        Playback = "playback",
    }
}

/// The `[plugins]` section. Empty lists are left out when saving: a written
/// `command = []` next to a hand-added `[[plugins.command]]` would make the
/// file invalid TOML (a key defined twice).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginsConfig {
    /// `[[plugins.command]]` entries.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<CommandConfig>,
    /// `[[plugins.hook]]` entries.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hook: Vec<HookConfig>,
    /// `[[plugins.process]]` entries.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub process: Vec<ProcessConfig>,
}

/// A custom command: a program started from a menu with the selected tracks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandConfig {
    /// Menu text.
    pub name: String,
    /// Executable: a full path, or a file name looked up in Lorem's folder,
    /// the system folders and `PATH` (`.exe` is added when there is no
    /// extension; `.bat`/`.cmd` must be written out).
    pub program: String,
    /// Format strings, one argument each.
    #[serde(deserialize_with = "one_or_many")]
    pub args: Vec<String>,
    /// Format strings repeated for every selected track, after `args`.
    #[serde(deserialize_with = "one_or_many")]
    pub track_args: Vec<String>,
    pub mode: CommandMode,
    /// Folder the program starts in (a format string); Lorem's own when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    pub console: ConsoleMode,
    #[serde(deserialize_with = "one_or_many")]
    pub show_in: Vec<ShowIn>,
    pub enabled: bool,
}

impl Default for CommandConfig {
    fn default() -> CommandConfig {
        CommandConfig {
            name: String::new(),
            program: String::new(),
            args: Vec::new(),
            track_args: Vec::new(),
            mode: CommandMode::Each,
            working_dir: None,
            console: ConsoleMode::Hidden,
            show_in: vec![ShowIn::Row],
            enabled: true,
        }
    }
}

impl CommandConfig {
    /// Whether the command belongs in the menu at `place`: enabled, valid and
    /// listed there.
    pub fn shows_in(&self, place: &ShowIn) -> bool {
        self.enabled && self.show_in.contains(place) && first_error(&command_issues(self)).is_none()
    }
}

/// A hook: a program started when an event happens (at most once per 250 ms
/// per hook; see [`super::hooks::HookDispatcher`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HookConfig {
    /// One of the [`EventKind`] spellings (`track_started`, `paused`, …).
    pub event: String,
    pub program: String,
    /// Format strings, one argument each: `%event%`, the track's fields and
    /// the event's extra values.
    #[serde(deserialize_with = "one_or_many")]
    pub args: Vec<String>,
    /// Folder the program starts in (a format string); Lorem's own when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    pub console: ConsoleMode,
    pub enabled: bool,
}

impl Default for HookConfig {
    fn default() -> HookConfig {
        HookConfig {
            event: String::new(),
            program: String::new(),
            args: Vec::new(),
            working_dir: None,
            console: ConsoleMode::Hidden,
            enabled: true,
        }
    }
}

impl HookConfig {
    /// The event, when it is a known spelling.
    pub fn event_kind(&self) -> Option<EventKind> {
        EventKind::parse(&self.event)
    }
}

/// A plugin process: started with Lorem, talks JSON lines over its standard
/// input/output (see [`super::protocol`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProcessConfig {
    /// Unique name; commands and replies are routed by it.
    pub name: String,
    pub program: String,
    /// Plain arguments (no expansion), one argument each.
    #[serde(deserialize_with = "one_or_many")]
    pub args: Vec<String>,
    /// Folder the program starts in; Lorem's own when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    pub enabled: bool,
    /// Start it again when it crashes (non-zero exit), at most 3 times, after
    /// 5 s, 30 s and 120 s.
    pub restart: bool,
}

impl Default for ProcessConfig {
    fn default() -> ProcessConfig {
        ProcessConfig {
            name: String::new(),
            program: String::new(),
            args: Vec::new(),
            working_dir: None,
            enabled: true,
            restart: true,
        }
    }
}

/// A list, also from a single value (`args = "%path%"`).
fn one_or_many<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany<T> {
        One(T),
        Many(Vec<T>),
    }
    Ok(match OneOrMany::<T>::deserialize(d)? {
        OneOrMany::One(v) => vec![v],
        OneOrMany::Many(v) => v,
    })
}

/// The list a [`Problem`] is in.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    Command,
    Hook,
    Process,
}

impl Section {
    /// `command`, `hook` or `process`, as in `[[plugins.command]]`.
    pub fn key(self) -> &'static str {
        match self {
            Section::Command => "command",
            Section::Hook => "hook",
            Section::Process => "process",
        }
    }
}

/// What is wrong with an entry.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Issue {
    /// `name` is empty.
    MissingName,
    /// Another entry of the same list has this name (ASCII case ignored).
    DuplicateName,
    /// `program` is empty.
    MissingProgram,
    /// `event` is empty.
    MissingEvent,
    UnknownEvent(String),
    UnknownMode(String),
    UnknownConsole(String),
    /// A `show_in` value that is not a menu.
    UnknownPlace(String),
    /// `mode = "none"` with `track_args`: they are not used.
    TrackArgsIgnored,
    /// `show_in` names no known menu: the command appears nowhere.
    NotShown,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Issue::MissingName => f.write_str("name is empty"),
            Issue::DuplicateName => f.write_str("another entry has the same name"),
            Issue::MissingProgram => f.write_str("program is empty"),
            Issue::MissingEvent => f.write_str("event is empty"),
            Issue::UnknownEvent(s) => write!(f, "unknown event \"{s}\""),
            Issue::UnknownMode(s) => write!(f, "unknown mode \"{s}\" (each, all or none)"),
            Issue::UnknownConsole(s) => write!(f, "unknown console \"{s}\" (hidden or visible)"),
            Issue::UnknownPlace(s) => {
                write!(f, "unknown show_in value \"{s}\" (row, tree or playback)")
            }
            Issue::TrackArgsIgnored => f.write_str("track_args are not used with mode \"none\""),
            Issue::NotShown => f.write_str("show_in names no menu, the command is never shown"),
        }
    }
}

/// A problem [`validate`] found, as data (the Preferences page words it).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Problem {
    pub section: Section,
    /// Position in its list.
    pub index: usize,
    /// The entry's name (a hook's event text), trimmed; may be empty.
    pub name: String,
    pub issue: Issue,
}

impl Problem {
    /// The entry does not run (warnings — unused `track_args`, a command shown
    /// nowhere, two commands with one name — do not stop it).
    pub fn is_error(&self) -> bool {
        match self.issue {
            Issue::DuplicateName => self.section == Section::Process,
            _ => is_error(&self.issue),
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "plugins.{}[{}]", self.section.key(), self.index)?;
        if !self.name.is_empty() {
            write!(f, " \"{}\"", self.name)?;
        }
        write!(f, ": {}", self.issue)
    }
}

/// Every problem of every entry, enabled or not, in list order.
pub fn validate(cfg: &PluginsConfig) -> Vec<Problem> {
    let mut out = Vec::new();
    let mut names = HashSet::new();
    for (index, c) in cfg.command.iter().enumerate() {
        let name = c.name.trim();
        let mut issues = command_issues(c);
        if !name.is_empty() && !names.insert(name.to_ascii_lowercase()) {
            issues.insert(0, Issue::DuplicateName);
        }
        push(&mut out, Section::Command, index, name, issues);
    }
    for (index, h) in cfg.hook.iter().enumerate() {
        push(
            &mut out,
            Section::Hook,
            index,
            h.event.trim(),
            hook_issues(h),
        );
    }
    names.clear();
    for (index, p) in cfg.process.iter().enumerate() {
        let name = p.name.trim();
        let mut issues = process_issues(p);
        if !name.is_empty() && !names.insert(name.to_ascii_lowercase()) {
            issues.insert(0, Issue::DuplicateName);
        }
        push(&mut out, Section::Process, index, name, issues);
    }
    out
}

fn push(out: &mut Vec<Problem>, section: Section, index: usize, name: &str, issues: Vec<Issue>) {
    out.extend(issues.into_iter().map(|issue| Problem {
        section,
        index,
        name: name.to_string(),
        issue,
    }));
}

/// Errors stop an entry from running; the rest are warnings.
fn is_error(issue: &Issue) -> bool {
    !matches!(
        issue,
        Issue::TrackArgsIgnored | Issue::NotShown | Issue::DuplicateName
    )
}

/// The first issue that stops an entry from running.
pub(crate) fn first_error(issues: &[Issue]) -> Option<Issue> {
    issues.iter().find(|i| is_error(i)).cloned()
}

/// A command's own issues (duplicates need the whole list).
pub(crate) fn command_issues(c: &CommandConfig) -> Vec<Issue> {
    let mut v = Vec::new();
    if c.name.trim().is_empty() {
        v.push(Issue::MissingName);
    }
    if c.program.trim().is_empty() {
        v.push(Issue::MissingProgram);
    }
    if let CommandMode::Other(s) = &c.mode {
        v.push(Issue::UnknownMode(s.clone()));
    }
    if let ConsoleMode::Other(s) = &c.console {
        v.push(Issue::UnknownConsole(s.clone()));
    }
    for place in &c.show_in {
        if let ShowIn::Other(s) = place {
            v.push(Issue::UnknownPlace(s.clone()));
        }
    }
    if c.mode == CommandMode::None && !c.track_args.is_empty() {
        v.push(Issue::TrackArgsIgnored);
    }
    if !c.show_in.iter().any(ShowIn::is_known) {
        v.push(Issue::NotShown);
    }
    v
}

/// A hook's issues.
pub(crate) fn hook_issues(h: &HookConfig) -> Vec<Issue> {
    let mut v = Vec::new();
    if h.event.trim().is_empty() {
        v.push(Issue::MissingEvent);
    } else if h.event_kind().is_none() {
        v.push(Issue::UnknownEvent(h.event.clone()));
    }
    if h.program.trim().is_empty() {
        v.push(Issue::MissingProgram);
    }
    if let ConsoleMode::Other(s) = &h.console {
        v.push(Issue::UnknownConsole(s.clone()));
    }
    v
}

/// A plugin process's own issues (duplicates need the whole list).
pub(crate) fn process_issues(p: &ProcessConfig) -> Vec<Issue> {
    let mut v = Vec::new();
    if p.name.trim().is_empty() {
        v.push(Issue::MissingName);
    }
    if p.program.trim().is_empty() {
        v.push(Issue::MissingProgram);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The section as the lead embeds it: a `plugins` key of the settings.
    #[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(default)]
    struct Doc {
        plugins: PluginsConfig,
    }

    const EXAMPLE: &str = r#"
[[plugins.command]]
name = "Open in tag editor"
program = 'C:\Tools\TagEditor\tageditor.exe'
args = ["--batch"]
track_args = ["%path%"]
mode = "all"
working_dir = '%folder%'
console = "hidden"
show_in = ["row", "tree"]
enabled = true

[[plugins.command]]
name = "Search lyrics"
program = "browser.exe"
args = "%artist% %title%"

[[plugins.hook]]
event = "track_started"
program = 'C:\Tools\notify.exe'
args = ["Now playing", "%artist% – %title%"]

[[plugins.process]]
name = "scrobbler"
program = 'C:\Tools\py\python.exe'
args = ['C:\Tools\scrobbler.py']
restart = false
"#;

    fn parse(text: &str) -> PluginsConfig {
        toml::from_str::<Doc>(text).expect("valid toml").plugins
    }

    #[test]
    fn example_parses_with_defaults() {
        let p = parse(EXAMPLE);
        assert_eq!(p.command.len(), 2);
        let c = &p.command[0];
        assert_eq!(c.name, "Open in tag editor");
        assert_eq!(c.program, r"C:\Tools\TagEditor\tageditor.exe");
        assert_eq!(c.args, ["--batch"]);
        assert_eq!(c.track_args, ["%path%"]);
        assert_eq!(c.mode, CommandMode::All);
        assert_eq!(c.working_dir.as_deref(), Some("%folder%"));
        assert_eq!(c.console, ConsoleMode::Hidden);
        assert_eq!(c.show_in, [ShowIn::Row, ShowIn::Tree]);
        assert!(c.enabled);
        // A single string is one argument; everything else defaults.
        let d = &p.command[1];
        assert_eq!(d.args, ["%artist% %title%"]);
        assert_eq!(d.mode, CommandMode::Each);
        assert_eq!(d.show_in, [ShowIn::Row]);
        assert_eq!(d.working_dir, None);
        assert!(d.enabled);
        let h = &p.hook[0];
        assert_eq!(h.event_kind(), Some(EventKind::TrackStarted));
        assert_eq!(h.args, ["Now playing", "%artist% – %title%"]);
        assert_eq!(h.console, ConsoleMode::Hidden);
        assert!(h.enabled);
        let pr = &p.process[0];
        assert_eq!(pr.name, "scrobbler");
        assert_eq!(pr.args, [r"C:\Tools\scrobbler.py"]);
        assert!(pr.enabled);
        assert!(!pr.restart);
        assert!(validate(&p).is_empty(), "{:?}", validate(&p));
    }

    #[test]
    fn round_trips_through_toml() {
        let p = parse(EXAMPLE);
        let text = toml::to_string(&Doc { plugins: p.clone() }).expect("serialize");
        assert_eq!(parse(&text), p);
        // An unset working folder is left out rather than written empty.
        assert_eq!(text.matches("working_dir").count(), 1, "{text}");
    }

    #[test]
    fn empty_section_and_defaults() {
        assert_eq!(parse(""), PluginsConfig::default());
        assert_eq!(parse("[plugins]\n"), PluginsConfig::default());
        let text = toml::to_string(&Doc::default()).expect("serialize");
        assert_eq!(parse(&text), PluginsConfig::default());
        // Only the header: hand-added `[[plugins.command]]` tables then stay
        // valid TOML.
        assert_eq!(text.trim(), "[plugins]", "{text}");
        let p = parse("[[plugins.process]]\nname = 'x'\nprogram = 'x.exe'\n");
        assert!(p.process[0].enabled && p.process[0].restart);
    }

    #[test]
    fn unknown_spellings_are_kept_and_reported() {
        let p = parse(
            r#"
[[plugins.command]]
name = "A"
program = "a.exe"
mode = "every"
console = "Fullscreen"
show_in = ["row", "toolbar"]

[[plugins.hook]]
event = "track_begun"
program = "b.exe"
"#,
        );
        let c = &p.command[0];
        assert_eq!(c.mode, CommandMode::Other("every".into()));
        assert_eq!(c.console, ConsoleMode::Other("Fullscreen".into()));
        assert_eq!(c.show_in, [ShowIn::Row, ShowIn::Other("toolbar".into())]);
        let problems = validate(&p);
        let issues: Vec<&Issue> = problems.iter().map(|p| &p.issue).collect();
        assert_eq!(
            issues,
            [
                &Issue::UnknownMode("every".into()),
                &Issue::UnknownConsole("Fullscreen".into()),
                &Issue::UnknownPlace("toolbar".into()),
                &Issue::UnknownEvent("track_begun".into()),
            ]
        );
        assert!(problems.iter().all(Problem::is_error));
        // Saving writes the text back as it was.
        let text = toml::to_string(&Doc { plugins: p.clone() }).expect("serialize");
        assert!(text.contains("mode = \"every\""), "{text}");
        assert!(text.contains("\"toolbar\""), "{text}");
        assert_eq!(parse(&text), p);
    }

    #[test]
    fn spellings_ignore_case_and_spaces() {
        assert_eq!(CommandMode::parse(" ALL "), CommandMode::All);
        assert_eq!(ConsoleMode::parse("Visible"), ConsoleMode::Visible);
        assert_eq!(ShowIn::parse("playBack"), ShowIn::Playback);
        assert!(!ShowIn::parse("menu").is_known());
        assert_eq!(CommandMode::None.to_string(), "none");
        assert_eq!(
            CommandMode::ALL,
            &[CommandMode::Each, CommandMode::All, CommandMode::None]
        );
    }

    #[test]
    fn validation_reports_problems_as_data() {
        let cfg = PluginsConfig {
            command: vec![
                CommandConfig {
                    name: " ".into(),
                    program: "".into(),
                    ..CommandConfig::default()
                },
                CommandConfig {
                    name: "Tag".into(),
                    program: "t.exe".into(),
                    mode: CommandMode::None,
                    track_args: vec!["%path%".into()],
                    show_in: vec![],
                    ..CommandConfig::default()
                },
                CommandConfig {
                    name: "tag".into(),
                    program: "t2.exe".into(),
                    enabled: false,
                    ..CommandConfig::default()
                },
            ],
            hook: vec![
                HookConfig {
                    event: "".into(),
                    program: "x.exe".into(),
                    ..HookConfig::default()
                },
                HookConfig {
                    event: "paused".into(),
                    program: " ".into(),
                    ..HookConfig::default()
                },
            ],
            process: vec![
                ProcessConfig {
                    name: "p".into(),
                    program: "p.exe".into(),
                    ..ProcessConfig::default()
                },
                ProcessConfig {
                    name: "P".into(),
                    program: "".into(),
                    ..ProcessConfig::default()
                },
            ],
        };
        let found: Vec<(Section, usize, Issue, bool)> = validate(&cfg)
            .into_iter()
            .map(|p| (p.section, p.index, p.issue.clone(), p.is_error()))
            .collect();
        assert_eq!(
            found,
            [
                (Section::Command, 0, Issue::MissingName, true),
                (Section::Command, 0, Issue::MissingProgram, true),
                (Section::Command, 1, Issue::TrackArgsIgnored, false),
                (Section::Command, 1, Issue::NotShown, false),
                (Section::Command, 2, Issue::DuplicateName, false),
                (Section::Hook, 0, Issue::MissingEvent, true),
                (Section::Hook, 1, Issue::MissingProgram, true),
                (Section::Process, 1, Issue::DuplicateName, true),
                (Section::Process, 1, Issue::MissingProgram, true),
            ]
        );
    }

    #[test]
    fn problems_read_well() {
        let p = Problem {
            section: Section::Command,
            index: 2,
            name: "Open".into(),
            issue: Issue::UnknownMode("every".into()),
        };
        assert_eq!(
            p.to_string(),
            "plugins.command[2] \"Open\": unknown mode \"every\" (each, all or none)"
        );
        let q = Problem {
            section: Section::Hook,
            index: 0,
            name: String::new(),
            issue: Issue::MissingEvent,
        };
        assert_eq!(q.to_string(), "plugins.hook[0]: event is empty");
    }

    #[test]
    fn shows_in_needs_enabled_valid_and_listed() {
        let c = CommandConfig {
            name: "A".into(),
            program: "a.exe".into(),
            show_in: vec![ShowIn::Row, ShowIn::Playback],
            ..CommandConfig::default()
        };
        assert!(c.shows_in(&ShowIn::Row));
        assert!(c.shows_in(&ShowIn::Playback));
        assert!(!c.shows_in(&ShowIn::Tree));
        let off = CommandConfig {
            enabled: false,
            ..c.clone()
        };
        assert!(!off.shows_in(&ShowIn::Row));
        let broken = CommandConfig {
            program: String::new(),
            ..c
        };
        assert!(!broken.shows_in(&ShowIn::Row));
    }
}

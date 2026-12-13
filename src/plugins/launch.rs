//! What to start and how: [`Launch`]es planned from custom commands, turned
//! into [`std::process::Command`]s. Every argument is passed as one argv entry
//! (never through `cmd.exe /c`), and the program itself is never expanded, so
//! track metadata cannot pick what runs.

use std::fmt;
use std::io;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};

use super::config::{command_issues, first_error, CommandConfig, CommandMode, ConsoleMode, Issue};
use super::event::EventKind;
use super::fields::{expand, expand_one, TrackFields};
use crate::playlist::titleformat::FieldSource;

/// `CREATE_NO_WINDOW`: a console program runs without a console window.
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// `CREATE_NEW_CONSOLE`: a console program gets a console window of its own.
const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

/// The most processes one `mode = "each"` command starts at once; a larger
/// selection is refused rather than starting hundreds of programs.
pub const MAX_EACH: usize = 100;

/// Where a launch comes from, for messages about it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Origin {
    /// A custom command, by name.
    Command(String),
    /// The hook at this position of the hook list, run for this event.
    Hook { index: usize, event: EventKind },
    /// A launch handed to [`super::runner::Runner::launch`] directly.
    Direct,
}

/// One process to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub origin: Origin,
    /// Executable (see [`CommandConfig::program`]).
    pub program: String,
    /// The final arguments, one argv entry each.
    pub args: Vec<String>,
    /// Folder to start in; `None` or blank: Lorem's own.
    pub working_dir: Option<String>,
    /// A console window of its own (`console = "visible"`); otherwise none.
    pub visible: bool,
}

/// Why a custom command starts nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanError {
    /// `enabled = false`.
    Disabled,
    /// The first problem that stops the command (see [`super::config::validate`]).
    Invalid(Issue),
    /// `mode` is `each` or `all` and no track is selected.
    NoTracks,
    /// `mode = "each"` with more selected tracks than [`MAX_EACH`].
    TooManyTracks { count: usize, max: usize },
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanError::Disabled => f.write_str("the command is disabled"),
            PlanError::Invalid(issue) => issue.fmt(f),
            PlanError::NoTracks => f.write_str("no track is selected"),
            PlanError::TooManyTracks { count, max } => write!(
                f,
                "{count} tracks selected; mode \"each\" starts at most {max} processes"
            ),
        }
    }
}

impl std::error::Error for PlanError {}

impl CommandConfig {
    /// The processes to start for `selection` (pure: nothing is started and
    /// the disk is not touched):
    /// - `each`: one per track; `args` then `track_args`, both expanded with
    ///   that track;
    /// - `all`: one; `args` expanded with the fields every selected track
    ///   shares ([`TrackFields::common`]), then `track_args` once per track;
    /// - `none`: one; `args` expanded without fields (they expand to nothing),
    ///   the selection is ignored.
    ///
    /// `working_dir` is expanded like `args`; a result that is blank means
    /// Lorem's own folder.
    pub fn plan(&self, selection: &[TrackFields]) -> Result<Vec<Launch>, PlanError> {
        if !self.enabled {
            return Err(PlanError::Disabled);
        }
        if let Some(issue) = first_error(&command_issues(self)) {
            return Err(PlanError::Invalid(issue));
        }
        let make = |args: Vec<String>, ctx: &dyn FieldSource| Launch {
            origin: Origin::Command(self.name.trim().to_string()),
            program: self.program.trim().to_string(),
            args,
            working_dir: self
                .working_dir
                .as_deref()
                .map(|w| expand_one(w, ctx))
                .filter(|w| !w.trim().is_empty()),
            visible: self.console == ConsoleMode::Visible,
        };
        match &self.mode {
            CommandMode::Each => {
                if selection.is_empty() {
                    return Err(PlanError::NoTracks);
                }
                if selection.len() > MAX_EACH {
                    return Err(PlanError::TooManyTracks {
                        count: selection.len(),
                        max: MAX_EACH,
                    });
                }
                Ok(selection
                    .iter()
                    .map(|t| {
                        let mut args = expand(&self.args, t);
                        args.extend(expand(&self.track_args, t));
                        make(args, t)
                    })
                    .collect())
            }
            CommandMode::All => {
                if selection.is_empty() {
                    return Err(PlanError::NoTracks);
                }
                let common = TrackFields::common(selection);
                let mut args = expand(&self.args, &common);
                for t in selection {
                    args.extend(expand(&self.track_args, t));
                }
                Ok(vec![make(args, &common)])
            }
            CommandMode::None => {
                let none = TrackFields::new();
                Ok(vec![make(expand(&self.args, &none), &none)])
            }
            CommandMode::Other(s) => Err(PlanError::Invalid(Issue::UnknownMode(s.clone()))),
        }
    }
}

/// How the standard streams of a started process are connected.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Streams {
    /// Commands and hooks: nothing (or the own console of a visible one).
    Detached,
    /// Plugin processes: pipes to Lorem, never a console window.
    Piped,
}

/// The [`Command`] for `launch`: arguments one by one, the working folder,
/// the console window flags and the standard streams.
pub(crate) fn command(launch: &Launch, streams: Streams) -> Command {
    let mut cmd = Command::new(launch.program.trim());
    cmd.args(&launch.args);
    if let Some(dir) = launch
        .working_dir
        .as_deref()
        .filter(|d| !d.trim().is_empty())
    {
        cmd.current_dir(dir);
    }
    match streams {
        Streams::Piped => {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW);
        }
        Streams::Detached if launch.visible => {
            // Lorem has no console of its own, so "inherit" passes no handles
            // and the new console's own streams are used.
            cmd.stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .creation_flags(CREATE_NEW_CONSOLE);
        }
        Streams::Detached => {
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW);
        }
    }
    cmd
}

/// Starts a command or hook process (does not wait for it).
pub(crate) fn spawn_detached(launch: &Launch) -> io::Result<Child> {
    command(launch, Streams::Detached).spawn()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::config::ShowIn;
    use std::ffi::OsStr;
    use std::path::Path;

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn track(n: u32, title: &str) -> TrackFields {
        TrackFields::new()
            .with("artist", "Northern Static")
            .with("album", "Low Tide Radio")
            .with("title", title)
            .with("tracknumber", n.to_string())
            .with(
                "path",
                format!(r"C:\Music\Low Tide Radio\{n:02} {title}.flac"),
            )
            .with("folder", r"C:\Music\Low Tide Radio")
    }

    fn cmd(mode: CommandMode) -> CommandConfig {
        CommandConfig {
            name: " Tag it ".into(),
            program: r" C:\Tools\tag.exe ".into(),
            args: strings(&["--album", "%album%", "[%title%]"]),
            track_args: strings(&["%path%"]),
            mode,
            working_dir: Some("%folder%".into()),
            show_in: vec![ShowIn::Row],
            ..CommandConfig::default()
        }
    }

    #[test]
    fn each_starts_one_process_per_track() {
        let sel = [track(1, "Harbour Lights"), track(2, "Undertow")];
        let plan = cmd(CommandMode::Each).plan(&sel).expect("plan");
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].origin, Origin::Command("Tag it".into()));
        assert_eq!(plan[0].program, r"C:\Tools\tag.exe");
        assert_eq!(
            plan[0].args,
            [
                "--album",
                "Low Tide Radio",
                "Harbour Lights",
                r"C:\Music\Low Tide Radio\01 Harbour Lights.flac"
            ]
        );
        assert_eq!(plan[1].args[2], "Undertow");
        assert_eq!(
            plan[1].working_dir.as_deref(),
            Some(r"C:\Music\Low Tide Radio")
        );
        assert!(!plan[0].visible);
    }

    #[test]
    fn all_starts_one_process_with_every_track() {
        let sel = [track(1, "Harbour Lights"), track(2, "Undertow")];
        let plan = cmd(CommandMode::All).plan(&sel).expect("plan");
        assert_eq!(plan.len(), 1);
        // The titles differ, so the optional block drops out.
        assert_eq!(
            plan[0].args,
            [
                "--album",
                "Low Tide Radio",
                "",
                r"C:\Music\Low Tide Radio\01 Harbour Lights.flac",
                r"C:\Music\Low Tide Radio\02 Undertow.flac",
            ]
        );
        assert_eq!(
            plan[0].working_dir.as_deref(),
            Some(r"C:\Music\Low Tide Radio")
        );
    }

    #[test]
    fn none_ignores_the_selection() {
        let mut c = cmd(CommandMode::None);
        c.track_args.clear();
        c.console = ConsoleMode::Visible;
        let plan = c.plan(&[track(1, "Harbour Lights")]).expect("plan");
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].args, ["--album", "", ""]);
        // The working folder expanded to nothing: Lorem's own.
        assert_eq!(plan[0].working_dir, None);
        assert!(plan[0].visible);
        assert_eq!(c.plan(&[]).expect("no tracks needed").len(), 1);
    }

    #[test]
    fn refusals() {
        assert_eq!(cmd(CommandMode::Each).plan(&[]), Err(PlanError::NoTracks));
        assert_eq!(cmd(CommandMode::All).plan(&[]), Err(PlanError::NoTracks));
        let many: Vec<TrackFields> = (0..=MAX_EACH as u32).map(|n| track(n, "x")).collect();
        assert_eq!(
            cmd(CommandMode::Each).plan(&many),
            Err(PlanError::TooManyTracks {
                count: MAX_EACH + 1,
                max: MAX_EACH
            })
        );
        assert_eq!(cmd(CommandMode::All).plan(&many).map(|p| p.len()), Ok(1));
        let off = CommandConfig {
            enabled: false,
            ..cmd(CommandMode::Each)
        };
        assert_eq!(off.plan(&many), Err(PlanError::Disabled));
        let no_program = CommandConfig {
            program: "  ".into(),
            ..cmd(CommandMode::Each)
        };
        assert_eq!(
            no_program.plan(&many[..1]),
            Err(PlanError::Invalid(Issue::MissingProgram))
        );
        let odd = cmd(CommandMode::Other("every".into()));
        assert_eq!(
            odd.plan(&many[..1]),
            Err(PlanError::Invalid(Issue::UnknownMode("every".into())))
        );
        assert_eq!(
            PlanError::TooManyTracks {
                count: 150,
                max: 100
            }
            .to_string(),
            "150 tracks selected; mode \"each\" starts at most 100 processes"
        );
    }

    #[test]
    fn arguments_are_passed_one_by_one() {
        let launch = Launch {
            origin: Origin::Direct,
            program: "tool.exe".into(),
            args: strings(&[
                "two words",
                "",
                "a \"quoted\" & | < > ^ % text",
                "C:\\dir\\",
            ]),
            working_dir: Some(r"C:\Windows".into()),
            visible: false,
        };
        let c = command(&launch, Streams::Detached);
        assert_eq!(c.get_program(), OsStr::new("tool.exe"));
        let args: Vec<&OsStr> = c.get_args().collect();
        assert_eq!(
            args,
            [
                OsStr::new("two words"),
                OsStr::new(""),
                OsStr::new("a \"quoted\" & | < > ^ % text"),
                OsStr::new("C:\\dir\\"),
            ]
        );
        assert_eq!(c.get_current_dir(), Some(Path::new(r"C:\Windows")));
        let blank = Launch {
            working_dir: Some("  ".into()),
            ..launch
        };
        assert_eq!(command(&blank, Streams::Piped).get_current_dir(), None);
    }
}

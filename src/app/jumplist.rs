//! Taskbar jump list (§16): the "Tasks" category — Play/Pause, Next, Previous,
//! Stop, Open files… — each a shortcut to this executable with a command line
//! switch (`args::parse`); a running instance receives it through single-instance
//! forwarding.
//!
//! The list is plain data ([`tasks`]); `sys::jumplist::commit` writes it. That
//! happens once per normal start ([`start`]) and again when the interface
//! language changes (the titles are written in the language of the moment,
//! §18), on a short background thread: the shell writes a file and the UI
//! thread never waits for the disk (§5.1).

use std::path::Path;

use crate::i18n::Lang;
use crate::sys::com::ComGuard;
use crate::sys::jumplist::{self, Task};
use crate::{log_error, log_info};

/// The tasks in display order: title (a `[jumplist]` text key) and command
/// line switch.
pub const TASKS: &[(&str, &str)] = &[
    ("jumplist.play_pause", "/playpause"),
    ("jumplist.next", "/next"),
    ("jumplist.previous", "/prev"),
    ("jumplist.stop", "/stop"),
    ("jumplist.open_files", "/openfiles"),
];

/// The jump list tasks for the executable `exe`, which also provides the icon
/// (its first icon, resource 1 of res/lorem.rc), titled in the interface
/// language.
pub fn tasks(exe: &Path) -> Vec<Task> {
    tasks_in(crate::i18n::lang(), exe)
}

/// [`tasks`] titled in `lang`.
pub fn tasks_in(lang: Lang, exe: &Path) -> Vec<Task> {
    TASKS
        .iter()
        .map(|(title, arguments)| Task {
            title: crate::i18n::text_in(lang, title).to_string(),
            path: exe.to_path_buf(),
            arguments: arguments.to_string(),
            icon_path: exe.to_path_buf(),
            icon_index: 0,
        })
        .collect()
}

/// Why this run leaves the jump list alone, if it does: tests and development
/// runs (`LOREM_HOME`) and the demo fixture never change the user's shell state,
/// and a portable copy (README §17.1) leaves nothing outside its own folder —
/// the shell keeps the list in the user profile.
pub fn skip_reason(lorem_home: bool, demo: bool, portable: bool) -> Option<&'static str> {
    if lorem_home {
        Some("LOREM_HOME is set")
    } else if demo {
        Some("demo fixture")
    } else if portable {
        Some("portable mode")
    } else {
        None
    }
}

/// Commits the jump list, on a background thread; failures are only logged.
/// Skipped (and logged) when [`skip_reason`] says so. Call it from the instance
/// that shows the window, after any explicit AppUserModelID is set and the
/// interface language is known.
pub fn start(demo: bool, portable: bool) {
    if let Some(why) = skip_reason(std::env::var_os("LOREM_HOME").is_some(), demo, portable) {
        log_info!("jump list: not updated ({why})");
        return;
    }
    let exe = match std::env::current_exe() {
        Ok(p) => crate::sys::shell::shell_path(&p),
        Err(e) => {
            log_error!("jump list: program path: {e}");
            return;
        }
    };
    let tasks = tasks(&exe);
    let spawned = std::thread::Builder::new()
        .name("jumplist".to_string())
        .spawn(move || {
            let _com = ComGuard::sta();
            match jumplist::commit(&tasks) {
                Ok(()) => log_info!("jump list: {} tasks committed", tasks.len()),
                Err(e) => log_error!("jump list: {e}"),
            }
        });
    if let Err(e) = spawned {
        log_error!("jump list: thread: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::args::{parse, Command};
    use std::path::PathBuf;

    #[test]
    fn tasks_follow_the_readme_order() {
        let exe = PathBuf::from(r"C:\Program Files\Lorem\lorem.exe");
        let t = tasks_in(Lang::En, &exe);
        let titles: Vec<&str> = t.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Play/Pause",
                "Next",
                "Previous",
                "Stop",
                "Open files\u{2026}"
            ]
        );
        let args: Vec<&str> = t.iter().map(|t| t.arguments.as_str()).collect();
        assert_eq!(
            args,
            ["/playpause", "/next", "/prev", "/stop", "/openfiles"]
        );
        for task in &t {
            assert_eq!(task.path, exe);
            assert_eq!(task.icon_path, exe);
            assert_eq!(task.icon_index, 0);
        }
        // In Turkish, the same tasks with Turkish titles.
        let tr: Vec<String> = tasks_in(Lang::Tr, &exe)
            .into_iter()
            .map(|t| t.title)
            .collect();
        assert_eq!(
            tr,
            [
                "\u{c7}al/Duraklat",
                "Sonraki",
                "\u{d6}nceki",
                "Durdur",
                "Dosyalar\u{131} a\u{e7}\u{2026}"
            ]
        );
    }

    #[test]
    fn task_arguments_are_commands() {
        let expected = [
            Command::PlayPause,
            Command::Next,
            Command::Prev,
            Command::Stop,
            Command::OpenDialog,
        ];
        for ((_, arg), cmd) in TASKS.iter().zip(expected) {
            let a = parse([arg.to_string()]);
            assert_eq!(a.commands, vec![cmd], "{arg}");
            assert!(a.errors.is_empty() && a.file_types.is_none(), "{arg}");
        }
    }

    #[test]
    fn tests_and_demo_runs_leave_the_jump_list_alone() {
        assert_eq!(skip_reason(true, false, false), Some("LOREM_HOME is set"));
        assert_eq!(skip_reason(true, true, true), Some("LOREM_HOME is set"));
        assert_eq!(skip_reason(false, true, false), Some("demo fixture"));
        assert_eq!(skip_reason(false, false, false), None);
    }

    #[test]
    fn portable_copies_leave_the_jump_list_alone() {
        assert_eq!(skip_reason(false, false, true), Some("portable mode"));
        assert_eq!(skip_reason(false, true, true), Some("demo fixture"));
    }
}

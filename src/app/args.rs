//! Command line parsing (§16 commands, §20.2 snapshot mode).

use super::model::PlayStatus;
use crate::ui::state::{LayoutKind, Pane};
use crate::ui::theme::ThemeMode;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub enum MenuSpec {
    Context(i32, i32),
    MenuBar(String),
    Combo(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotOpts {
    pub out: PathBuf,
    pub layout: LayoutKind,
    pub theme: ThemeMode,
    pub scale: f32,
    pub size: (i32, i32),
    pub fixture: bool,
    pub state: PlayStatus,
    pub tab: Option<usize>,
    pub select: Option<Vec<usize>>,
    pub focus: Option<usize>,
    pub pane: Option<Pane>,
    pub hover: Option<(i32, i32)>,
    pub press: Option<(i32, i32)>,
    pub menu: Option<MenuSpec>,
    pub dialog: Option<String>,
    pub lang: Option<String>,
    /// Splitter overrides for the §20.4 limit snapshots (96-DPI units).
    pub side_w: Option<i32>,
    pub art_h: Option<i32>,
    pub lib_w: Option<i32>,
    pub right_w: Option<i32>,
    /// Layout B tree: search filter text and view (`display.tree_view` keys).
    pub tree_filter: Option<String>,
    pub tree_view: Option<crate::library::tree::View>,
    pub alt: bool,
    /// `--waveform`: the playing track's seekbar shows a demo waveform (Faz 25).
    pub waveform: bool,
    /// `--chapters`: the playing demo track has chapter marks (Faz 24).
    pub chapters: bool,
    /// `--plugins`: the demo `[plugins]` custom commands are in the menus
    /// (Faz 30).
    pub plugins: bool,
    /// `--quick-tags`: the demo quick tag presets (Faz 45) are in the menus.
    pub quick_tags: bool,
    /// `--external-tags`: the first demo track has tags stored in the
    /// library (Faz 47).
    pub external_tags: bool,
    /// `--cd`: a CD drive (`D:`) with the demo disc, which plays in the
    /// "Audio CD" playlist (Faz 39).
    pub cd: bool,
    /// `--custom lt,lb,rt,rb[,density]`: the custom layout's panels by place
    /// (`-` for none; Faz 32's visualization snapshots).
    pub custom: Option<crate::ui::layout_c::Spec>,
}

impl Default for SnapshotOpts {
    fn default() -> SnapshotOpts {
        SnapshotOpts {
            out: PathBuf::from("snapshot.png"),
            layout: LayoutKind::Classic,
            theme: ThemeMode::Light,
            scale: 1.0,
            size: (1280, 769),
            fixture: true,
            state: PlayStatus::Playing,
            tab: None,
            select: None,
            focus: None,
            pane: None,
            hover: None,
            press: None,
            menu: None,
            dialog: None,
            lang: None,
            side_w: None,
            art_h: None,
            lib_w: None,
            right_w: None,
            tree_filter: None,
            tree_view: None,
            alt: false,
            waveform: false,
            chapters: false,
            plugins: false,
            quick_tags: false,
            external_tags: false,
            cd: false,
            custom: None,
        }
    }
}

/// `lt,lb,rt,rb[,density]` panel keys of the custom layout (`-` for none).
pub fn parse_custom(s: &str) -> Option<crate::ui::layout_c::Spec> {
    use crate::ui::layout_c::{Density, Panel, Spec};
    let parts: Vec<&str> = s.split(',').map(str::trim).collect();
    if parts.len() < 4 || parts.len() > 5 {
        return None;
    }
    let mut place = [None; 4];
    for (p, v) in place.iter_mut().zip(&parts) {
        if *v != "-" {
            *p = Some(Panel::parse(v)?);
        }
    }
    let density = match parts.get(4) {
        Some(d) => Density::parse(d)?,
        None => Density::Detailed,
    };
    Some(
        Spec {
            left: [place[0], place[1]],
            right: [place[2], place[3]],
            density,
        }
        .normalized(),
    )
}

/// Remote/one-shot commands forwarded to the running instance (§16).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Prev,
    /// Add files to the active playlist.
    Add(Vec<String>),
    /// Add to the queue.
    Enqueue(Vec<String>),
    /// Plain files: add and play the first one.
    Open(Vec<String>),
    /// `/openfiles` (jump list "Open files…"): show the File › Open dialog.
    OpenDialog,
}

/// Installer switches `/register-filetypes` and `/unregister-filetypes` (§16): run
/// without a window and exit; never forwarded to a running instance.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FileTypesAction {
    Register,
    Unregister,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Args {
    pub snapshot: Option<SnapshotOpts>,
    pub fixture_demo: bool,
    pub render: Option<String>,
    pub commands: Vec<Command>,
    pub errors: Vec<String>,
    pub file_types: Option<FileTypesAction>,
}

fn parse_pair(s: &str, sep: char) -> Option<(i32, i32)> {
    let (a, b) = s.split_once(sep)?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

/// `2,5-7` → [2, 5, 6, 7].
pub fn parse_index_list(s: &str) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match part.split_once('-') {
            Some((a, b)) => {
                let a: usize = a.trim().parse().ok()?;
                let b: usize = b.trim().parse().ok()?;
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                if hi - lo > 1_000_000 {
                    return None;
                }
                out.extend(lo..=hi);
            }
            None => out.push(part.parse().ok()?),
        }
    }
    Some(out)
}

fn parse_menu(s: &str) -> Option<MenuSpec> {
    if let Some(rest) = s.strip_prefix("context@") {
        let (x, y) = parse_pair(rest, ',')?;
        return Some(MenuSpec::Context(x, y));
    }
    if let Some(rest) = s.strip_prefix("menubar:") {
        return Some(MenuSpec::MenuBar(rest.to_string()));
    }
    if let Some(rest) = s.strip_prefix("combo:") {
        return Some(MenuSpec::Combo(rest.to_string()));
    }
    None
}

pub fn parse<I: IntoIterator<Item = String>>(argv: I) -> Args {
    let argv: Vec<String> = argv.into_iter().collect();
    let mut a = Args::default();
    let mut snap: Option<SnapshotOpts> = None;
    let mut i = 0;
    let mut files: Vec<String> = Vec::new();
    let mut mode: Option<&str> = None;
    while i < argv.len() {
        let arg = argv.get(i).cloned().unwrap_or_default();
        let (key, inline) = match arg.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        let value = |i: &mut usize| -> Option<String> {
            if let Some(v) = &inline {
                return Some(v.clone());
            }
            *i += 1;
            argv.get(*i).cloned()
        };
        let lower = key.to_ascii_lowercase();
        match lower.as_str() {
            "--snapshot" => {
                let out = value(&mut i).unwrap_or_else(|| "snapshot.png".into());
                let s = snap.get_or_insert_with(SnapshotOpts::default);
                s.out = PathBuf::from(out);
            }
            "--fixture" => {
                let v = value(&mut i).unwrap_or_default();
                let demo = v.eq_ignore_ascii_case("demo");
                a.fixture_demo = demo;
                if let Some(s) = snap.as_mut() {
                    s.fixture = demo;
                }
                if !demo && !v.eq_ignore_ascii_case("none") {
                    a.errors.push(format!("unknown fixture: {v}"));
                }
            }
            "--render" => a.render = value(&mut i),
            "--layout" | "--theme" | "--scale" | "--size" | "--state" | "--tab" | "--select"
            | "--focus" | "--pane" | "--hover" | "--press" | "--menu" | "--dialog" | "--lang"
            | "--side-width" | "--art-height" | "--lib-width" | "--right-width"
            | "--tree-filter" | "--tree-view" | "--custom" => {
                let v = value(&mut i).unwrap_or_default();
                let s = snap.get_or_insert_with(SnapshotOpts::default);
                let ok = match lower.as_str() {
                    "--layout" => LayoutKind::parse(&v).map(|l| s.layout = l).is_some(),
                    "--theme" => ThemeMode::parse(&v).map(|t| s.theme = t).is_some(),
                    "--scale" => v
                        .parse::<f32>()
                        .ok()
                        .filter(|x| (0.5..=4.0).contains(x))
                        .map(|x| s.scale = x)
                        .is_some(),
                    "--size" => parse_pair(&v.to_ascii_lowercase(), 'x')
                        .filter(|&(w, h)| w > 0 && h > 0 && w <= 8192 && h <= 8192)
                        .map(|p| s.size = p)
                        .is_some(),
                    "--state" => match v.as_str() {
                        "playing" => {
                            s.state = PlayStatus::Playing;
                            true
                        }
                        "paused" => {
                            s.state = PlayStatus::Paused;
                            true
                        }
                        "stopped" => {
                            s.state = PlayStatus::Stopped;
                            true
                        }
                        _ => false,
                    },
                    "--tab" => v.parse().ok().map(|t| s.tab = Some(t)).is_some(),
                    "--select" => parse_index_list(&v).map(|l| s.select = Some(l)).is_some(),
                    "--focus" => v.parse().ok().map(|f| s.focus = Some(f)).is_some(),
                    "--pane" => match v.as_str() {
                        "list" => {
                            s.pane = Some(Pane::List);
                            true
                        }
                        "tree" => {
                            s.pane = Some(Pane::Tree);
                            true
                        }
                        "side" => {
                            s.pane = Some(Pane::Side);
                            true
                        }
                        _ => false,
                    },
                    "--hover" => parse_pair(&v, ',').map(|p| s.hover = Some(p)).is_some(),
                    "--press" => parse_pair(&v, ',').map(|p| s.press = Some(p)).is_some(),
                    "--menu" => parse_menu(&v).map(|m| s.menu = Some(m)).is_some(),
                    "--dialog" => {
                        s.dialog = Some(v.clone());
                        true
                    }
                    "--lang" => {
                        s.lang = Some(v.clone());
                        true
                    }
                    "--side-width" => v.parse().ok().map(|x| s.side_w = Some(x)).is_some(),
                    "--art-height" => v.parse().ok().map(|x| s.art_h = Some(x)).is_some(),
                    "--lib-width" => v.parse().ok().map(|x| s.lib_w = Some(x)).is_some(),
                    "--right-width" => v.parse().ok().map(|x| s.right_w = Some(x)).is_some(),
                    "--tree-filter" => {
                        s.tree_filter = Some(v.clone());
                        true
                    }
                    "--tree-view" => crate::library::tree::View::parse(&v)
                        .map(|t| s.tree_view = Some(t))
                        .is_some(),
                    "--custom" => parse_custom(&v).map(|c| s.custom = Some(c)).is_some(),
                    _ => false,
                };
                if !ok {
                    a.errors.push(format!("invalid value for {key}: {v}"));
                }
            }
            "--waveform" => {
                snap.get_or_insert_with(SnapshotOpts::default).waveform = true;
            }
            "--chapters" => {
                snap.get_or_insert_with(SnapshotOpts::default).chapters = true;
            }
            "--quick-tags" => {
                snap.get_or_insert_with(SnapshotOpts::default).quick_tags = true;
            }
            "--external-tags" => {
                snap.get_or_insert_with(SnapshotOpts::default).external_tags = true;
            }
            "--plugins" => {
                snap.get_or_insert_with(SnapshotOpts::default).plugins = true;
            }
            "--cd" => {
                snap.get_or_insert_with(SnapshotOpts::default).cd = true;
            }
            "--alt" => {
                snap.get_or_insert_with(SnapshotOpts::default).alt = true;
            }
            "/play" => a.commands.push(Command::Play),
            "/pause" => a.commands.push(Command::Pause),
            "/playpause" => a.commands.push(Command::PlayPause),
            "/stop" => a.commands.push(Command::Stop),
            "/next" => a.commands.push(Command::Next),
            "/prev" => a.commands.push(Command::Prev),
            "/add" => mode = Some("add"),
            "/enqueue" => mode = Some("enqueue"),
            "/openfiles" => a.commands.push(Command::OpenDialog),
            "/register-filetypes" => a.file_types = Some(FileTypesAction::Register),
            "/unregister-filetypes" => a.file_types = Some(FileTypesAction::Unregister),
            _ => {
                if arg.starts_with("--") {
                    a.errors.push(format!("unknown option: {arg}"));
                } else {
                    match mode {
                        Some("add") | Some("enqueue") => files.push(arg.clone()),
                        _ => files.push(arg.clone()),
                    }
                }
            }
        }
        i += 1;
    }
    if !files.is_empty() {
        a.commands.push(match mode {
            Some("add") => Command::Add(files),
            Some("enqueue") => Command::Enqueue(files),
            _ => Command::Open(files),
        });
    }
    a.snapshot = snap;
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Args {
        parse(s.split_whitespace().map(String::from))
    }

    #[test]
    fn snapshot_options() {
        assert!(
            p("--snapshot out.png --waveform")
                .snapshot
                .expect("snapshot")
                .waveform
        );
        assert!(!p("--snapshot out.png").snapshot.expect("snapshot").waveform);
        let a = p("--snapshot out.png --layout b --theme dark --scale 1.5 --size 800x469 --fixture demo --state paused --tab 2 --select 2,5-7 --focus 3 --pane tree --hover 10,20 --menu context@100,200");
        let s = a.snapshot.clone().unwrap_or_default();
        assert_eq!(s.out, PathBuf::from("out.png"));
        assert_eq!(s.layout, LayoutKind::Advanced);
        assert_eq!(s.theme, ThemeMode::Dark);
        assert_eq!(s.scale, 1.5);
        assert_eq!(s.size, (800, 469));
        assert_eq!(s.state, PlayStatus::Paused);
        assert_eq!(s.tab, Some(2));
        assert_eq!(s.select, Some(vec![2, 5, 6, 7]));
        assert_eq!(s.focus, Some(3));
        assert_eq!(s.pane, Some(Pane::Tree));
        assert_eq!(s.hover, Some((10, 20)));
        assert_eq!(s.menu, Some(MenuSpec::Context(100, 200)));
        assert!(a.errors.is_empty(), "{:?}", a.errors);
        // Faz 32: the custom layout's panels.
        use crate::ui::layout_c::{Density, Panel};
        let a =
            p("--snapshot out.png --layout c --custom spectrum,-,peak_meter,oscilloscope,compact");
        let c = a.snapshot.and_then(|s| s.custom).expect("custom");
        assert_eq!(c.left, [Some(Panel::Spectrum), None]);
        assert_eq!(c.right, [Some(Panel::PeakMeter), Some(Panel::Oscilloscope)]);
        assert_eq!(c.density, Density::Compact);
        assert_eq!(
            parse_custom("art,art,-,-").map(|c| c.left),
            Some([Some(Panel::Art), None])
        );
        assert!(parse_custom("spectrum,-,-").is_none());
        assert!(parse_custom("bogus,-,-,-").is_none());
        assert_eq!(p("--custom x").errors.len(), 1);
    }

    #[test]
    fn commands() {
        let a = p("/playpause");
        assert_eq!(a.commands, vec![Command::PlayPause]);
        let a = p("/enqueue a.flac b.flac");
        assert_eq!(
            a.commands,
            vec![Command::Enqueue(vec!["a.flac".into(), "b.flac".into()])]
        );
        let a = p("x.mp3");
        assert_eq!(a.commands, vec![Command::Open(vec!["x.mp3".into()])]);
        assert!(p("--bogus").errors.len() == 1);
        assert!(p("--size 0x5").errors.len() == 1);
    }

    #[test]
    fn shell_switches() {
        assert_eq!(p("/openfiles").commands, vec![Command::OpenDialog]);
        assert_eq!(p("/OpenFiles").commands, vec![Command::OpenDialog]);
        // The installer switches are not commands: nothing to forward.
        let a = p("/register-filetypes");
        assert_eq!(a.file_types, Some(FileTypesAction::Register));
        assert!(a.commands.is_empty() && a.errors.is_empty());
        let a = p("/UNREGISTER-FILETYPES");
        assert_eq!(a.file_types, Some(FileTypesAction::Unregister));
        assert!(a.commands.is_empty() && a.errors.is_empty());
        assert_eq!(p("/playpause").file_types, None);
    }
}

//! Developer tasks: `cargo xtask <command>`.
//!
//! * `gen-fixtures [--many N] [--out DIR]` — test audio files (tagged WAVs for scans).
//! * `icon` — render the logo with WIC/Direct2D and pack `res/lorem.ico`.
//! * `icon-sheet [OUT.png]` — every menu icon at 100, 150 and 200 % (Faz 49).
//! * `snapshots [dir] [filter]` — render the §20.4 snapshot review matrix.
//!   `--size WxH` / `--lang tr` render it at another window size or language;
//!   `--trimmed` lists the texts each snapshot had to cut short (`trimmed.txt`).

use std::path::PathBuf;
use std::process::ExitCode;

mod bench;
mod fixtures;
mod fixtures_mf;
mod icon;
mod icon_sheet;
mod package;
mod snapshots;

fn repo_root() -> PathBuf {
    let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    here.parent().map(|p| p.to_path_buf()).unwrap_or(here)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("");
    let rest = if args.len() > 1 { &args[1..] } else { &[][..] };
    let result = match cmd {
        "bench-library" => bench::run(&repo_root(), rest),
        "gen-fixtures" => fixtures::run(&repo_root(), rest),
        "icon" => icon::run(&repo_root(), rest),
        "icon-sheet" => icon_sheet::run(&repo_root(), rest),
        "package" => package::run(&repo_root(), rest),
        "snapshots" => snapshots::run(&repo_root(), rest),
        _ => {
            eprintln!(
                "usage: cargo xtask <command> [args]\n\
                 \x20 bench-library [TRACKS] [--db FILE] [--folder DIR]... [--no-bench] [--sort-only] [--runs N]\n\
                 \x20 gen-fixtures [--many N | --flac-album] [--out DIR]\n\
                 \x20 icon\n\
                 \x20 icon-sheet [OUT.png]\n\
                 \x20 package [--arch x64,x86,arm64] [--skip-build] [--no-setup] [--out DIR]\n\
                 \x20 snapshots [DIR] [FILTER | --golden] [--size WxH] [--lang L] [--trimmed]"
            );
            Err("unknown command".to_string())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask {cmd}: {e}");
            ExitCode::FAILURE
        }
    }
}

//! Developer tasks: `cargo xtask <command>`.
//!
//! * `icon` — render the logo with WIC/Direct2D and pack `res/lorem.ico`.
//! * `snapshots [dir] [filter]` — render the §20.4 snapshot review matrix.

use std::path::PathBuf;
use std::process::ExitCode;

mod icon;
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
        "icon" => icon::run(&repo_root(), rest),
        "snapshots" => snapshots::run(&repo_root(), rest),
        _ => {
            eprintln!("usage: cargo xtask <icon|snapshots>");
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

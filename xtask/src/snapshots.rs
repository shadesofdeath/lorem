//! `cargo xtask snapshots <dir> [filter|--golden]` — renders the §20.4 review matrix
//! (`--golden`: only the images kept in `tests/golden/`).

use lorem::app::args;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::ui::snapshot::{GOLDEN, MATRIX};
use std::path::Path;

pub fn run(root: &Path, rest: &[String]) -> Result<(), String> {
    let dir = rest
        .first()
        .map(|d| root.join(d))
        .unwrap_or_else(|| root.join("scratch").join("snapshots"));
    let filter = rest.get(1).cloned().unwrap_or_default();
    let golden = filter == "--golden";
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let _com = ComGuard::mta();
    let gfx = Gfx::new().map_err(|e| e.to_string())?;
    let mut n = 0;
    for (name, argline) in MATRIX {
        if golden {
            if !GOLDEN.contains(name) {
                continue;
            }
        } else if !filter.is_empty() && !name.contains(filter.as_str()) {
            continue;
        }
        let out = dir.join(format!("{name}.png"));
        let mut argv: Vec<String> = vec!["--snapshot".into(), out.display().to_string()];
        argv.extend(argline.split_whitespace().map(String::from));
        argv.extend(["--fixture".into(), "demo".into()]);
        let parsed = args::parse(argv);
        if !parsed.errors.is_empty() {
            return Err(format!("{name}: {:?}", parsed.errors));
        }
        let Some(opts) = parsed.snapshot else {
            return Err(format!("{name}: no snapshot options"));
        };
        let target = lorem::ui::snapshot::render(&gfx, &opts).map_err(|e| e.to_string())?;
        target.save_png(&gfx, &out).map_err(|e| e.to_string())?;
        n += 1;
    }
    println!("{n} snapshots → {}", dir.display());
    Ok(())
}

//! Golden images (§20.3): approved snapshots in `tests/golden/` must not change
//! unintentionally. Regenerate deliberately with
//! `cargo xtask snapshots tests/golden --golden` and note it in DECISIONS.md.

use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::ui::snapshot::{matrix_opts, render, GOLDEN};
use std::path::PathBuf;

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
}

#[test]
fn goldens_match() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let mut failures = Vec::new();
    for name in GOLDEN {
        let path = golden_dir().join(format!("{name}.png"));
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
        let want = lorem::sys::wic::decode_bytes(&gfx, &bytes, 0, 0).expect("decode");
        let opts = matrix_opts(name, &path).expect("matrix entry");
        let t = render(&gfx, &opts).expect("render");
        let got = t.bgra().expect("bgra");
        assert_eq!((t.w, t.h), (want.w, want.h), "{name}: size");
        // Count pixels whose channels differ by more than a rounding step.
        let differing = got
            .chunks_exact(4)
            .zip(want.data.chunks_exact(4))
            .filter(|(a, b)| a.iter().zip(b.iter()).any(|(x, y)| x.abs_diff(*y) > 2))
            .count();
        let allowed = (t.w * t.h) as usize / 2000; // 0.05 %
        if differing > allowed {
            failures.push(format!("{name}: {differing} pixels differ"));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

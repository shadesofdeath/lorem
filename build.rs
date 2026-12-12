//! Build script: embeds the icon, manifest and version information, and compiles the
//! vendored C/C++ libraries (see `third_party/`).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=res/lorem.rc");
    println!("cargo:rerun-if-changed=res/lorem.manifest");
    println!("cargo:rerun-if-changed=res/lorem.ico");

    let ico = Path::new("res/lorem.ico");
    if !ico.exists() {
        // Bootstrap: `cargo xtask icon` renders the real icon with WIC; until then a
        // tiny placeholder keeps the resource compiler happy.
        let _ = fs::write(ico, placeholder_ico());
    }

    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let mut parts = version.split('.').map(|p| {
        p.chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse::<u32>()
            .unwrap_or(0)
    });
    let (major, minor, patch) = (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    );
    let macros = vec![
        format!("LOREM_VER_MAJOR={major}"),
        format!("LOREM_VER_MINOR={minor}"),
        format!("LOREM_VER_PATCH={patch}"),
        format!("LOREM_VER_STR=\"{version}\""),
    ];
    let res_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into())).join("res");
    let include = vec![res_dir.to_string_lossy().to_string()];
    if let Err(e) = embed_resource::compile(
        "res/lorem.rc",
        embed_resource::ParamsMacrosAndIncludeDirs(macros, include),
    )
    .manifest_required()
    {
        println!("cargo:warning=resource compilation failed: {e}");
    }

    vendored::build();
}

/// 16×16 32-bit icon: dark square with a white "L" (same geometry as the real logo).
fn placeholder_ico() -> Vec<u8> {
    let n = 16usize;
    let mut bgra = vec![0u8; n * n * 4];
    for y in 0..n {
        for x in 0..n {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let in_square = (1.0..15.0).contains(&fx) && (1.0..15.0).contains(&fy);
            let in_l = ((5.0..6.6).contains(&fx) && (4.0..12.0).contains(&fy))
                || ((5.0..11.0).contains(&fx) && (10.4..12.0).contains(&fy));
            let (r, g, b, a) = if in_l {
                (255, 255, 255, 255)
            } else if in_square {
                (0x1F, 0x1F, 0x1F, 255)
            } else {
                (0, 0, 0, 0)
            };
            // bottom-up rows
            let row = n - 1 - y;
            let i = (row * n + x) * 4;
            bgra[i] = b;
            bgra[i + 1] = g;
            bgra[i + 2] = r;
            bgra[i + 3] = a;
        }
    }
    let mask_row = 4usize; // 16 bits padded to 32
    let mask = vec![0u8; mask_row * n];
    let mut img = Vec::new();
    let header: [u32; 10] = [40, n as u32, (n * 2) as u32, 0, 0, 0, 0, 0, 0, 0];
    img.extend_from_slice(&header[0].to_le_bytes());
    img.extend_from_slice(&header[1].to_le_bytes());
    img.extend_from_slice(&header[2].to_le_bytes());
    img.extend_from_slice(&1u16.to_le_bytes()); // planes
    img.extend_from_slice(&32u16.to_le_bytes()); // bit count
    for v in &header[4..10] {
        img.extend_from_slice(&v.to_le_bytes());
    }
    img.extend_from_slice(&bgra);
    img.extend_from_slice(&mask);
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(n as u8);
    out.push(n as u8);
    out.push(0);
    out.push(0);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&(img.len() as u32).to_le_bytes());
    out.extend_from_slice(&22u32.to_le_bytes());
    out.extend_from_slice(&img);
    out
}

mod vendored {
    /// Vendored C libraries are added in later phases (libopus, WavPack, Monkey's Audio).
    pub fn build() {}
}

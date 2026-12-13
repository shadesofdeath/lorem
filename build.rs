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
    //! libopus, WavPack and the Monkey's Audio SDK (`third_party/`), compiled statically
    //! with `cc`. Portable C / C++ only: no assembly and no compile-time SIMD flags, so
    //! x86_64, i686 and aarch64 all build (Monkey's Audio picks its SIMD filters at run
    //! time with CPUID). The C code is always optimised, also in debug builds.

    use std::env;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::SystemTime;

    pub fn build() {
        println!("cargo:rerun-if-changed=third_party");
        println!("cargo:rerun-if-changed=src/sys/ape_shim.cpp");
        let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into()));
        let root = manifest.join("third_party");
        opus(&root.join("opus"));
        wavpack(&root.join("wavpack"));
        mac(&root.join("mac"), &manifest.join("src/sys/ape_shim.cpp"));
    }

    fn files(dir: &Path, ext: &str, skip: &[&str]) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = fs::read_dir(dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|e| e == ext))
                    .filter(|p| {
                        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                        !skip.contains(&name)
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.sort();
        out
    }

    fn base() -> cc::Build {
        let mut b = cc::Build::new();
        b.opt_level(2)
            .debug(false)
            .warnings(false)
            .cargo_warnings(false)
            .define("_CRT_SECURE_NO_WARNINGS", None);
        b
    }

    fn newest(paths: &[PathBuf]) -> Option<SystemTime> {
        paths
            .iter()
            .filter_map(|p| fs::metadata(p).and_then(|m| m.modified()).ok())
            .max()
    }

    /// Compiles `sources` into `lib<name>` unless the library in `OUT_DIR` is newer than
    /// every source, header and this build script (the C code takes a while to build).
    fn compile(mut b: cc::Build, name: &str, sources: &[PathBuf], headers: &[PathBuf]) {
        let out = PathBuf::from(env::var("OUT_DIR").unwrap_or_else(|_| ".".into()));
        let lib = out.join(format!("{name}.lib"));
        let mut inputs = sources.to_vec();
        inputs.extend_from_slice(headers);
        inputs.push(PathBuf::from("build.rs"));
        let built = fs::metadata(&lib).and_then(|m| m.modified()).ok();
        if let (Some(built), Some(src)) = (built, newest(&inputs)) {
            if built > src {
                println!("cargo:rustc-link-search=native={}", out.display());
                println!("cargo:rustc-link-lib=static={name}");
                return;
            }
        }
        b.files(sources);
        b.compile(name);
    }

    fn opus(dir: &Path) {
        let mut sources = Vec::new();
        let mut headers = Vec::new();
        for sub in ["src", "celt", "silk", "silk/float"] {
            sources.extend(files(&dir.join(sub), "c", &[]));
            headers.extend(files(&dir.join(sub), "h", &[]));
        }
        headers.extend(files(&dir.join("include"), "h", &[]));
        let mut b = base();
        for inc in ["include", "src", "celt", "silk", "silk/float"] {
            b.include(dir.join(inc));
        }
        b.define("OPUS_BUILD", None)
            .define("USE_ALLOCA", None)
            .define("HAVE_LRINT", None)
            .define("HAVE_LRINTF", None)
            .define("PACKAGE_VERSION", "\"1.5.2\"");
        compile(b, "lorem_opus", &sources, &headers);
    }

    fn wavpack(dir: &Path) {
        let sources = files(&dir.join("src"), "c", &[]);
        let mut headers = files(&dir.join("src"), "h", &[]);
        headers.extend(files(&dir.join("include"), "h", &[]));
        let mut b = base();
        b.include(dir.join("include"))
            .include(dir.join("src"))
            .define("ENABLE_LEGACY", None)
            .define("ENABLE_DSD", None);
        compile(b, "lorem_wavpack", &sources, &headers);
    }

    fn mac(dir: &Path, shim: &Path) {
        let lib = dir.join("Source/MACLib");
        let shared = dir.join("Source/Shared");
        let mut sources = files(&lib, "cpp", &[]);
        sources.extend(files(&lib.join("Old"), "cpp", &[]));
        sources.extend(files(&shared, "cpp", &[]));
        sources.push(shim.to_path_buf());
        let mut headers = files(&lib, "h", &[]);
        headers.extend(files(&lib.join("Old"), "h", &[]));
        headers.extend(files(&shared, "h", &[]));
        let mut b = base();
        b.cpp(true)
            .flag("/EHsc")
            .include(&lib)
            .include(&shared)
            .define("PLATFORM_WINDOWS", None)
            .define("UNICODE", None)
            .define("_UNICODE", None)
            .define("DLLEXPORT", "");
        compile(b, "lorem_mac", &sources, &headers);
    }
}

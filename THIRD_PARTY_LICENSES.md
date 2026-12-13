# Third-party licenses

Lorem is licensed under GPL-3.0-or-later (see `LICENSE`). It includes or links the
following third-party components; all licenses are GPL-3.0 compatible.

## Rust crates

| Crate | License | Purpose |
|---|---|---|
| windows, windows-core (Microsoft) | MIT OR Apache-2.0 | Win32 / COM / WinRT bindings |
| symphonia (and symphonia-* sub-crates) | MPL-2.0 | Audio decoding |
| lofty | MIT OR Apache-2.0 | Tag reading and writing |
| rusqlite, libsqlite3-sys | MIT | SQLite bindings |
| SQLite (bundled amalgamation) | Public domain | Library database |
| rubato, realfft, rustfft | MIT | Resampling |
| ebur128 | MIT | EBU R128 loudness (ReplayGain scanner) |
| serde, serde_json, toml | MIT OR Apache-2.0 | Configuration and API parsing |
| cc, embed-resource (build only) | MIT OR Apache-2.0 | Build tooling |

The full license texts of the crates are available in their source distributions on
crates.io. Transitive dependencies are listed by `cargo tree`; all of them are under
MIT, Apache-2.0, BSD, ISC, Zlib, MPL-2.0 or Unlicense terms.

## Vendored C/C++ libraries (`third_party/`, compiled statically by `build.rs`)

| Library | Version | License | License file | Purpose |
|---|---|---|---|---|
| libopus (Xiph.Org Foundation, Skype Limited, et al.) | 1.5.2 | BSD-3-Clause | `third_party/opus/COPYING` | Opus decoding; encoder for test fixtures |
| WavPack (David Bryant / Conifer Software) | 5.9.0 | BSD-3-Clause ("BSD Software License") | `third_party/wavpack/COPYING` | WavPack decoding; encoder for test fixtures |
| Monkey's Audio SDK (Matthew T. Ashland) | 13.61 | Monkey's Audio License Agreement (3-clause BSD) | `third_party/mac/License.txt` | APE decoding; compressor for test fixtures |

Only the files needed for the build are kept (no programs, tests, documentation or
build systems). Sources:

* libopus: `https://downloads.xiph.org/releases/opus/opus-1.5.2.tar.gz`
  (SHA-256 `65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1`); built as
  plain float C (no assembly, no intrinsics flags; DNN/DRED features off).
* WavPack: `https://github.com/dbry/WavPack/releases/download/5.9.0/wavpack-5.9.0.tar.xz`
  (SHA-256 `b5291bc4e6d69ebbd3da3800c5bf4a70f19bb92679b23e09b3b612c1e648d1ff`); built
  without assembly or threads, with DSD and legacy (pre-4.0) file support.
* Monkey's Audio SDK: `https://monkeysaudio.com/files/MAC_1361_SDK.zip`
  (SHA-256 `b733abc63555d5ae1cc70075a07d2ab1bd6527a6093c820382f82dd6a9dbd10c`); the
  `Source/MACLib` and needed `Source/Shared` files. Local change: in
  `Source/Shared/All.h` the Windows `DLLEXPORT` definition is wrapped in
  `#ifndef DLLEXPORT` so the static build can define it as empty (no symbols exported
  from the executable). Lorem's own C++ glue is `src/sys/ape_shim.cpp`.

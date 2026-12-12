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

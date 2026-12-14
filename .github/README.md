<div align="center">

# Lorem

**A dense, native music player for Windows.**

Written in Rust on plain Win32 and Direct2D. Compact, plain and fast, with no web views and no runtime to install.

[Download](https://github.com/shadesofdeath/lorem/releases/latest) · [Features](#features) · [Screenshots](#screenshots) · [Build](#building-from-source)

<img src="../docs/screenshots/advanced-dark.png" alt="Lorem: Advanced layout, dark theme, waveform seekbar and synced lyrics" width="880">

</div>

## Why Lorem

- **Native and light.** One executable of about 16 MB, nothing else to install. It opens in under 0.2 s and idles at about 7 MB of private memory with software rendering (GPU rendering adds the graphics driver's own memory).
- **Built for big libraries.** A 150,000-track library stays smooth, from search and the library tree to scrolling a playlist.
- **Plain by design.** No blur, shadows, gradients or animations. Light and Dark themes follow Windows; colours, fonts, the toolbar and the menus are yours to change.
- **Serious about sound.** Gapless playback, bit-perfect WASAPI exclusive and ASIO output, ReplayGain with true peak, DSD, and a DSP chain with a parametric EQ, convolution and VST3 effects.
- **English and Turkish** interface.

## Features

**Playback**
- Gapless playback, crossfade (album-aware), pause and stop fades, playback speed and resampling.
- WASAPI shared and exclusive (bit-perfect) output and **ASIO** drivers, an output device menu and automatic device switching.
- ReplayGain from tags or a built-in EBU R128 scanner (track, album or smart), with **true peak** and **loudness range (LRA)**.
- A **DSP chain** you put in order: a 10-band equalizer, a **parametric EQ** with [AutoEQ](https://github.com/jaakkopasanen/AutoEq) headphone profiles, headphone crossfeed, a **convolver** for impulse responses (room correction, headphone EQ), vinyl **click and hum removal**, and **VST3** effect plugins. Chains can be saved as presets.
- DSD (DSF/DFF) played as PCM, or sent to the DAC as **DoP** (exclusive mode or ASIO).
- Queue, Stop after current, album, queue or error, an **A-B loop**, intro scan, a **sleep timer** with a gentle fade, **chapters** and resume points for audiobooks and long mixes, and an option to keep the display on while playing.
- Playback orders: default, repeat, shuffle, and **smart shuffle**, which weighs ratings, plays and skips and keeps artists and albums apart.

**Library**
- Watched folders with live updates, an Artist › Album tree with Genre, Year and Folder views, a **filter panel** (genre, artist, album, composer, year…) and an **album grid** of covers.
- A **playlist manager** pane beside the playlist: every playlist with its track count and length, sorting, search and drag and drop.
- Instant search, a query language (`genre IS jazz AND rating GREATER 3`), autoplaylists and ready-made smart playlists.
- Ratings, play counts and skip counts, a **listening history with statistics** (top artists, albums and tracks, listening time per day and per hour), and rediscovery lists.
- A **similar-artist radio** built from your own library, with optional Last.fm suggestions.
- A **library health center**: duplicates, missing tags, album tag conflicts, track number gaps, missing covers, broken files, lossy sources, checksum errors and dynamic range.
- **Audio CDs**: play them, or rip them with secure reading, **AccurateRip** verification, MusicBrainz tags and a rip log.
- **Backup and restore** of settings, playlists, ratings, play counts and listening history in one file.

**Tags and files**
- Read and write tags for every supported format, plus a Properties window. Files that cannot hold tags keep them in the library.
- **BPM and key analysis**, and **quick tag** presets in the context menu.
- A **bulk tag editor**: ordered operations with a live preview, templates, regular expressions, numbering, tags from file names, MusicBrainz matching and undo.
- Import and export of ratings and play counts stored in tags.
- A **converter** (FLAC, ALAC, WavPack, APE, WAV, Opus, AAC, MP3, WMA) and a **file organizer** that moves, copies and renames files by pattern, with undo.

**Look and feel**
- Two layouts, **Classic** and **Advanced**, and a **Custom** layout you arrange panel by panel, with spectrum, peak meter, spectrogram and oscilloscope panels.
- A customizable **toolbar** (items, order, large icons, text labels) and menus, **colour schemes and fonts** of your own, and format strings for the title bar, status bar and tray.
- Line icons in every menu, drawn sharp at any scale in the theme's text colour.
- A **waveform seekbar**, custom columns, grouping, tabs, drag and drop, undo and redo.
- Synced lyrics from tags, `.lrc` files or LRCLIB, with word highlighting, click-to-seek, a search dialog and an editor.
- A **mini player** that stays on top, and album art from files, folders, MusicBrainz and the Cover Art Archive.

**Windows and services**
- Media keys and media controls (SMTC), taskbar buttons and progress, a tray icon, jump lists, single instance, file associations and global hotkeys.
- Last.fm and ListenBrainz scrobbling, Discord Rich Presence and update notifications. Nothing is downloaded or installed automatically.
- Internet radio with a station browser for radio-browser.info.
- **Plugins**: custom commands, event hooks and plugin processes that talk to Lorem over standard input and output.
- A Preferences window and a TOML config file, customizable shortcuts, and a portable mode.

**Formats:** FLAC, MP3, AAC/M4A, ALAC, Ogg Vorbis, Opus, WAV, AIFF, WavPack, APE, DSD (DSF/DFF), CUE sheets and internet radio (HTTP/Icecast). Anything else Windows Media Foundation can decode also plays.

## Screenshots

| | |
|---|---|
| <img src="../docs/screenshots/classic-light.png" alt="Classic layout, light theme"> | <img src="../docs/screenshots/parametric-eq.png" alt="Parametric EQ with an AutoEQ profile"> |
| Classic layout, light theme | Parametric EQ with a headphone profile |
| <img src="../docs/screenshots/statistics.png" alt="Listening statistics"> | <img src="../docs/screenshots/bulk-tags.png" alt="Bulk tag editor"> |
| Listening statistics | Bulk tag editor |
| <img src="../docs/screenshots/custom-dark.png" alt="Custom layout"> | <img src="../docs/screenshots/mini-player.png" alt="Mini player"> |
| Custom layout | Mini player |

## Download

Get the latest version from [Releases](https://github.com/shadesofdeath/lorem/releases/latest):

- **Setup** (`Lorem-<version>-x64-setup.exe`) installs Lorem to Program Files, with a Start menu shortcut and optional file types.
- **Portable** (`Lorem-<version>-x64-portable.zip`): unzip anywhere and run `Lorem.exe`. Settings and the library stay in a `data` folder next to it.

Builds are provided for **x64**, **x86** and **ARM64**. Lorem needs Windows 10 version 1809 or later, or Windows 11, and nothing else.

The executables are not code-signed, so Windows SmartScreen may warn the first time you run one: choose **More info**, then **Run anyway**.

## Building from source

You need the Rust stable toolchain for MSVC and the Visual Studio 2022 Build Tools (the MSVC compiler and the Windows SDK).

```powershell
git clone https://github.com/shadesofdeath/lorem
cd lorem
cargo build --release
```

The executable is written to `target\release\lorem.exe`. Other useful commands:

```powershell
$env:LOREM_NULL_OUTPUT = "1"; cargo test --all   # tests, with silent audio output
cargo xtask snapshots out                         # render the UI snapshot matrix to PNG files
cargo xtask package                               # portable zips and setups (needs Inno Setup 6)
```

Settings live in `%APPDATA%\Lorem` and the library database and caches in `%LOCALAPPDATA%\Lorem`. Set `LOREM_HOME` to use another folder.

## License

Lorem is free software under the [GNU General Public License, version 3 or later](../LICENSE). Third-party components and their licenses are listed in [THIRD_PARTY_LICENSES.md](../THIRD_PARTY_LICENSES.md).

# Lorem {{version}}

Released {{date}}.

Lorem is a dense, native music player for Windows, written in Rust on Win32 and
Direct2D/DirectWrite: compact, plain and functional, with Light and Dark themes that follow
Windows and an English and Turkish interface.

## Features

- **Two layouts:** Classic and Advanced, switched instantly from View › Layout.
- **Playback:** gapless, ReplayGain (tags and an EBU R128 scanner), queue, Stop after current,
  resume where you left off, pause/stop fades, crossfade, resampling, an equalizer window and
  playback speed.
- **Output:** WASAPI shared and exclusive (bit-perfect) modes, an output device menu and an
  automatic switch when the device changes.
- **Formats:** FLAC, MP3, AAC/M4A, ALAC, Ogg Vorbis, Opus, WAV, AIFF, WavPack, APE, DSD
  (DSF/DFF, played as PCM), CUE sheets and internet radio (HTTP/Icecast).
- **Library:** watched folders with live updates, an Artist › Album tree with Genre, Year and
  Folder views, instant search, a query language, autoplaylists, album artists and
  compilations, multi-value tags, play statistics and 1–5 ratings; smooth with 150,000 tracks.
- **Tags:** reading, writing, batch editing and tags from file names.
- **Album art:** embedded pictures, images in the folder, MusicBrainz and Cover Art Archive,
  a disk cache, export and embed.
- **Lyrics:** from tags, `.lrc`/`.txt` files next to the track, then LRCLIB; synced lines with
  auto-scroll and word highlighting, click a line to seek, ±0.5 s offset, save as `.lrc` or
  embed, a search dialog and an editor.
- **Playlists:** tabs, drag and drop, undo/redo, sorting by column, configurable columns, grouping,
  type-to-find, cut/copy/paste, Show in Explorer, removal of dead and duplicate entries,
  M3U/M3U8/PLS.
- **Internet radio:** a station browser for radio-browser.info.
- **Windows integration:** media keys and media controls (SMTC), taskbar buttons and progress,
  tray icon, jump list, single instance, file associations with "Enqueue in Lorem" and global
  hotkeys.
- **Services:** Last.fm and ListenBrainz scrobbling, Discord Rich Presence and update
  notifications (nothing is downloaded or installed automatically).
- **Settings:** a Preferences window and a TOML config file, customizable keyboard shortcuts and
  a portable mode.

## Downloads

{{files}}

- **Setup** installs to Program Files (the x64 and ARM64 setups as 64-bit programs) with a Start
  menu shortcut, an optional desktop shortcut and optional file types. Uninstalling removes the
  file types and keeps settings, library and playlists (`%APPDATA%\Lorem`,
  `%LOCALAPPDATA%\Lorem`).
- **Portable:** unzip anywhere and run `Lorem.exe`; because of `portable.txt` everything is kept
  in a `data` folder next to it.

Requirements: Windows 10 version 1809 or later, or Windows 11. Nothing else to install.

Check the downloads with `SHA256SUMS.txt`: `sha256sum -c SHA256SUMS.txt`, or
`Get-FileHash <file>` in PowerShell.

Lorem is free software under the GNU General Public License, version 3 or later (`LICENSE`);
third-party licenses are listed in `THIRD_PARTY_LICENSES.md`.

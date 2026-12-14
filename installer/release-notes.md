# Lorem {{version}}

Released {{date}}.

Lorem is a dense, native music player for Windows, written in Rust on Win32 and
Direct2D/DirectWrite: compact, plain and functional, with Light and Dark themes that follow
Windows and an English and Turkish interface.

## New in 0.2.2

A polish release: no new features, the same look, fewer rough edges at small window sizes and in
Turkish.

- Narrow playlists keep the Duration column: wide columns shrink first, then Title.
- The Properties panel's name column fits its longest name.
- A lyrics line cut by the panel's edge fades instead of showing half its letters.
- The empty-playlist hint wraps in a narrow panel.
- The Search lyrics window is larger (760×480), so artist, title and album names are readable.
- The Year box of the CD ripping window fits a full date.

## New in 0.2.1

- The main window opens smaller (1000×600) and centred on the screen. A window saved by 0.2.0
  that is larger than the screen opens at the new size once; sizes that fit are kept.
- **Icons in every menu:** the menu bar, context menus and the tray menu. They are line icons
  drawn sharp at any scale, in the theme's text colour.

## New in 0.2.0

- **ASIO output**, with DoP for DSD.
- A **DSP chain** you put in order (DSP Manager), with presets: equalizer, parametric EQ,
  crossfeed, a **convolver** for impulse responses, vinyl **click and hum removal** and **VST3**
  effect plugins with their own editors.
- **Audio CDs:** play them, or rip them with secure reading, AccurateRip verification,
  MusicBrainz tags and a rip log.
- An **album grid** of covers, a **filter panel** (genre, artist, album, year…), and spectrum,
  peak meter, spectrogram and oscilloscope panels for the Custom layout.
- A **playlist manager** pane, **backup and restore** of settings, playlists and statistics in
  one file.
- Your own **toolbar** and **menus**, **colour schemes and fonts**, and format strings for the
  title bar, status bar and tray.
- An **A-B loop**, more Stop after options (album, queue, error), intro scan and an option to
  keep the display on while playing.
- **BPM and key analysis**, **quick tag** presets, **true peak** and **loudness range (LRA)**
  in the ReplayGain scanner, and tags kept in the library for files that cannot hold them.

## Features

- **Layouts:** Classic and Advanced, switched instantly from View › Layout, and a Custom layout
  arranged panel by panel; a waveform seekbar and a mini player that stays on top.
- **Playback:** gapless, ReplayGain (tags and an EBU R128 scanner), queue, Stop after current,
  resume where you left off, pause/stop fades, album-aware crossfade, resampling, an equalizer
  window and playback speed; a sleep timer, chapters, resume points for long tracks, and a smart
  shuffle that weighs ratings, plays and skips and keeps artists and albums apart.
- **Sound:** a DSP chain with presets: a parametric EQ with AutoEQ headphone profiles (search,
  load, import and export), headphone crossfeed, convolution, vinyl click and hum removal and
  VST3 effects.
- **Output:** WASAPI shared and exclusive (bit-perfect) modes, ASIO drivers, an output device
  menu and an automatic switch when the device changes.
- **Formats:** FLAC, MP3, AAC/M4A, ALAC, Ogg Vorbis, Opus, WAV, AIFF, WavPack, APE, DSD
  (DSF/DFF, played as PCM or sent to the DAC as DoP), CUE sheets and internet radio
  (HTTP/Icecast).
- **Library:** watched folders with live updates, an Artist › Album tree with Genre, Year and
  Folder views, a filter panel, an album grid, instant search, a query language, autoplaylists,
  album artists and compilations, multi-value tags, play and skip counts and 1–5 ratings, BPM
  and key analysis and quick tag presets; smooth with 150,000 tracks. Ready-made smart
  playlists, a listening history with statistics, and a similar-artist radio built from the
  library (with optional Last.fm suggestions).
- **Library health center:** duplicates, missing tags, album tag conflicts, track number gaps,
  missing covers, broken files, lossy sources, checksum errors and dynamic range.
- **Tags:** reading, writing, a bulk tag editor with live preview (templates, regular
  expressions, numbering, tags from file names, MusicBrainz matching, undo), and import and
  export of ratings and play counts stored in tags.
- **Files:** a converter (FLAC, ALAC, WavPack, APE, WAV, Opus, AAC, MP3, WMA) and a file
  organizer that moves, copies and renames by pattern, with undo.
- **Album art:** embedded pictures, images in the folder, MusicBrainz and Cover Art Archive,
  a disk cache, export and embed.
- **Lyrics:** from tags, `.lrc`/`.txt` files next to the track, then LRCLIB; synced lines with
  auto-scroll and word highlighting, click a line to seek, ±0.5 s offset, save as `.lrc` or
  embed, a search dialog and an editor.
- **Playlists:** tabs, drag and drop, undo/redo, sorting by column, custom columns, grouping,
  type-to-find, cut/copy/paste, Show in Explorer, removal of dead and duplicate entries,
  M3U/M3U8/PLS.
- **Internet radio:** a station browser for radio-browser.info.
- **Windows integration:** media keys and media controls (SMTC), taskbar buttons and progress,
  tray icon, jump list, single instance, file associations with "Enqueue in Lorem" and global
  hotkeys.
- **Services:** Last.fm and ListenBrainz scrobbling, Discord Rich Presence and update
  notifications (nothing is downloaded or installed automatically).
- **Plugins:** custom commands, event hooks and plugin processes that talk to Lorem over
  standard input and output.
- **Audio CDs:** playback and secure ripping with AccurateRip.
- **Settings:** a Preferences window and a TOML config file, customizable keyboard shortcuts,
  toolbar, menus, colours and fonts, backup and restore, and a portable mode. Every menu item
  has its own icon.

## Downloads

{{files}}

- **Setup** installs to Program Files (the x64 and ARM64 setups as 64-bit programs) with a Start
  menu shortcut, an optional desktop shortcut and optional file types. Uninstalling removes the
  file types and keeps settings, library and playlists (`%APPDATA%\Lorem`,
  `%LOCALAPPDATA%\Lorem`).
- **Portable:** unzip anywhere and run `Lorem.exe`; because of `portable.txt` everything is kept
  in a `data` folder next to it.

Requirements: Windows 10 version 1809 or later, or Windows 11. Nothing else to install.

The executables are not code-signed, so Windows SmartScreen may warn the first time you run
one: choose More info, then Run anyway.

Check the downloads with `SHA256SUMS.txt`: `sha256sum -c SHA256SUMS.txt`, or
`Get-FileHash <file>` in PowerShell.

Lorem is free software under the GNU General Public License, version 3 or later (`LICENSE`);
third-party licenses are listed in `THIRD_PARTY_LICENSES.md`.

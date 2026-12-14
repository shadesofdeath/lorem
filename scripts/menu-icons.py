"""Generates src/ui/menu_icons.rs: the menu icons (Faz 49).

    python -I scripts/menu-icons.py > src/ui/menu_icons.rs && cargo fmt --all

Every icon is line art on the 16x16 design grid of src/ui/icons.rs: strokes
STROKE wide with round caps and joins (`Shape::Line`), circles (`Shape::Circle`)
and a few filled parts. Straight horizontal and vertical strokes sit on half
pixels, so they are sharp at 100 %. Each element is one of

    ("p", "svg path")       stroked; M L H V C A Z, absolute or relative
    ("f", "svg path")       filled
    ("c", cx, cy, r)        stroked circle
    ("d", cx, cy, r)        filled circle
    ("r", x0, y0, x1, y1, radius)   stroked rounded rectangle

Arcs become cubic Beziers (at most 90 degrees each).
"""

import math
import re
import sys

STROKE = 1.0

ICONS = [
    # --- File ---------------------------------------------------------------
    ("FOLDER", "Folder (Show in Explorer, Sort by path).", [
        ("p", "M1.5 12.5 V4.5 A1 1 0 0 1 2.5 3.5 H6 L7.5 5 H13.5 A1 1 0 0 1 14.5 6 V12.5 A1 1 0 0 1 13.5 13.5 H2.5 A1 1 0 0 1 1.5 12.5 Z"),
    ]),
    ("FOLDER_OPEN", "Open folder (Open…).", [
        ("p", "M1.5 12.5 V4.5 A1 1 0 0 1 2.5 3.5 H6 L7.5 5 H12 A1 1 0 0 1 13 6 V7.5"),
        ("p", "M1.5 12.5 L3.6 8.1 A1 1 0 0 1 4.5 7.5 H14 A0.6 0.6 0 0 1 14.55 8.35 L12.6 12.9 A1 1 0 0 1 11.7 13.5 H2.5 A1 1 0 0 1 1.5 12.5 Z"),
    ]),
    ("FOLDER_ADD", "Folder with a plus (Add folder…).", [
        ("p", "M1.5 12.5 V4.5 A1 1 0 0 1 2.5 3.5 H6 L7.5 5 H13.5 A1 1 0 0 1 14.5 6 V12.5 A1 1 0 0 1 13.5 13.5 H2.5 A1 1 0 0 1 1.5 12.5 Z"),
        ("p", "M8 7.5 V11.5 M6 9.5 H10"),
    ]),
    ("FOLDER_LIST", "Folder with lines (Configure folders…).", [
        ("p", "M1.5 12.5 V4.5 A1 1 0 0 1 2.5 3.5 H6 L7.5 5 H13.5 A1 1 0 0 1 14.5 6 V12.5 A1 1 0 0 1 13.5 13.5 H2.5 A1 1 0 0 1 1.5 12.5 Z"),
        ("p", "M4.5 8 H11.5 M4.5 10.5 H9"),
    ]),
    ("FOLDER_MOVE", "Folder with an arrow (Organize files…).", [
        ("p", "M1.5 12.5 V4.5 A1 1 0 0 1 2.5 3.5 H6 L7.5 5 H13.5 A1 1 0 0 1 14.5 6 V12.5 A1 1 0 0 1 13.5 13.5 H2.5 A1 1 0 0 1 1.5 12.5 Z"),
        ("p", "M5 9.5 H10.5 M8.5 7.5 L10.5 9.5 L8.5 11.5"),
    ]),
    ("FILE_ADD", "Page with a plus (Add files…).", [
        ("p", "M4 1.5 H9.5 L13 5 V13.5 A1 1 0 0 1 12 14.5 H4 A1 1 0 0 1 3 13.5 V2.5 A1 1 0 0 1 4 1.5 Z"),
        ("p", "M9.5 1.5 V4 A1 1 0 0 0 10.5 5 H13"),
        ("p", "M8 7.5 V12 M5.75 9.75 H10.25"),
    ]),
    ("FILE_LIST", "Page with a list (Load playlist…).", [
        ("p", "M4 1.5 H9.5 L13 5 V13.5 A1 1 0 0 1 12 14.5 H4 A1 1 0 0 1 3 13.5 V2.5 A1 1 0 0 1 4 1.5 Z"),
        ("p", "M9.5 1.5 V4 A1 1 0 0 0 10.5 5 H13"),
        ("p", "M5.5 8 H10.5 M5.5 10.5 H10.5 M5.5 13 H8.5"),
    ]),
    ("FILE_TEXT", "Page with a text line (Format from file name…).", [
        ("p", "M4 1.5 H9.5 L13 5 V13.5 A1 1 0 0 1 12 14.5 H4 A1 1 0 0 1 3 13.5 V2.5 A1 1 0 0 1 4 1.5 Z"),
        ("p", "M9.5 1.5 V4 A1 1 0 0 0 10.5 5 H13"),
        ("p", "M5.5 8.5 H10.5 M8 8.5 V12.5"),
    ]),
    ("FILE_X", "Page with a cross (Remove dead items).", [
        ("p", "M4 1.5 H9.5 L13 5 V13.5 A1 1 0 0 1 12 14.5 H4 A1 1 0 0 1 3 13.5 V2.5 A1 1 0 0 1 4 1.5 Z"),
        ("p", "M9.5 1.5 V4 A1 1 0 0 0 10.5 5 H13"),
        ("p", "M6 8 L10 12 M10 8 L6 12"),
    ]),
    ("GLOBE", "Globe (Add location…, the release page).", [
        ("c", 8, 8, 6.5),
        ("p", "M1.5 8 H14.5"),
        ("p", "M8 1.5 A3 6.5 0 0 1 8 14.5 A3 6.5 0 0 1 8 1.5 Z"),
    ]),
    ("LIST_ADD", "List with a plus (New playlist).", [
        ("p", "M2.5 3.5 H13.5 M2.5 7 H13.5 M2.5 10.5 H7.5"),
        ("p", "M11.5 9 V14 M9 11.5 H14"),
    ]),
    ("SAVE", "Floppy disk (Save playlist…, Save as…).", [
        ("p", "M3.5 2.5 H11 L13.5 5 V12.5 A1 1 0 0 1 12.5 13.5 H3.5 A1 1 0 0 1 2.5 12.5 V3.5 A1 1 0 0 1 3.5 2.5 Z"),
        ("p", "M5.5 2.5 V5.5 H10 V2.5"),
        ("p", "M5 13.5 V9.5 A0.5 0.5 0 0 1 5.5 9 H10.5 A0.5 0.5 0 0 1 11 9.5 V13.5"),
    ]),
    ("GEAR", "Gear (Preferences…).", "gear"),
    ("EXIT", "Arrow out of a door (Exit).", [
        ("p", "M6.5 2.5 H3.5 A1 1 0 0 0 2.5 3.5 V12.5 A1 1 0 0 0 3.5 13.5 H6.5"),
        ("p", "M6 8 H13.5 M10.5 5 L13.5 8 L10.5 11"),
    ]),
    # --- Edit ---------------------------------------------------------------
    ("UNDO", "Arrow turning back (Undo).", [
        ("p", "M5.5 3 L2.5 6 L5.5 9"),
        ("p", "M2.5 6 H10 A3.5 3.5 0 0 1 10 13 H6.5"),
    ]),
    ("REDO", "Arrow turning forward (Redo).", [
        ("p", "M10.5 3 L13.5 6 L10.5 9"),
        ("p", "M13.5 6 H6 A3.5 3.5 0 0 0 6 13 H9.5"),
    ]),
    ("CUT", "Scissors (Cut).", [
        ("c", 4.5, 11.5, 2),
        ("c", 11.5, 11.5, 2),
        ("p", "M5.7 9.9 L11.5 2 M10.3 9.9 L4.5 2"),
    ]),
    ("COPY", "Two pages (Copy, Duplicate).", [
        ("r", 5.5, 5.5, 14.5, 14.5, 1.5),
        ("p", "M10.5 5.5 V3 A1.5 1.5 0 0 0 9 1.5 H3 A1.5 1.5 0 0 0 1.5 3 V9 A1.5 1.5 0 0 0 3 10.5 H5.5"),
    ]),
    ("COPY_MINUS", "Two pages with a minus (Remove duplicates).", [
        ("r", 5.5, 5.5, 14.5, 14.5, 1.5),
        ("p", "M10.5 5.5 V3 A1.5 1.5 0 0 0 9 1.5 H3 A1.5 1.5 0 0 0 1.5 3 V9 A1.5 1.5 0 0 0 3 10.5 H5.5"),
        ("p", "M8 10 H12"),
    ]),
    ("PASTE", "Clipboard (Paste).", [
        ("p", "M5.5 2.5 H4 A1.5 1.5 0 0 0 2.5 4 V13 A1.5 1.5 0 0 0 4 14.5 H12 A1.5 1.5 0 0 0 13.5 13 V4 A1.5 1.5 0 0 0 12 2.5 H10.5"),
        ("r", 5.5, 1.5, 10.5, 4, 0.75),
        ("p", "M5.5 8 H10.5 M5.5 10.5 H8.5"),
    ]),
    ("SELECT_ALL", "Dashed square with a tick (Select all).", [
        ("p", "M2.5 4.5 V3.5 A1 1 0 0 1 3.5 2.5 H4.5 M7 2.5 H9 M11.5 2.5 H12.5 A1 1 0 0 1 13.5 3.5 V4.5"),
        ("p", "M13.5 7 V9 M13.5 11.5 V12.5 A1 1 0 0 1 12.5 13.5 H11.5 M9 13.5 H7 M4.5 13.5 H3.5 A1 1 0 0 1 2.5 12.5 V11.5 M2.5 9 V7"),
        ("p", "M5.5 8.2 L7.2 9.9 L10.5 6.5"),
    ]),
    ("INVERT", "Square, half filled (Invert selection).", [
        ("r", 2.5, 2.5, 13.5, 13.5, 1.5),
        ("f", "M12 4.5 V11.2 A0.8 0.8 0 0 1 11.2 12 H4.5 Z"),
    ]),
    ("TRASH", "Bin (Remove, Delete).", [
        ("p", "M2.5 4.5 H13.5"),
        ("p", "M6 4.5 V3 A1 1 0 0 1 7 2 H9 A1 1 0 0 1 10 3 V4.5"),
        ("p", "M3.8 4.5 L4.5 13.1 A1.5 1.5 0 0 0 6 14.5 H10 A1.5 1.5 0 0 0 11.5 13.1 L12.2 4.5"),
        ("p", "M6.75 7 V11.5 M9.25 7 V11.5"),
    ]),
    ("CROP", "Crop marks (Crop).", [
        ("p", "M4.5 1.5 V10.5 A1 1 0 0 0 5.5 11.5 H14.5"),
        ("p", "M1.5 4.5 H10.5 A1 1 0 0 1 11.5 5.5 V14.5"),
    ]),
    ("SORT", "Arrow down with lines (Sort).", [
        ("p", "M4.5 2.5 V13.5 M2 11 L4.5 13.5 L7 11"),
        ("p", "M9 3.5 H14 M9 7 H12.5 M9 10.5 H11"),
    ]),
    ("PERSON", "Person (Sort by artist).", [
        ("c", 8, 5, 2.75),
        ("p", "M2.5 14 A5.5 5 0 0 1 13.5 14"),
    ]),
    ("DISC", "Disc (Sort by album, audio CDs, Stop after album).", [
        ("c", 8, 8, 6.5),
        ("c", 8, 8, 1.75),
    ]),
    ("DISC_RIP", "Disc with an arrow down (Rip audio CD).", [
        ("c", 6.5, 6.5, 5),
        ("c", 6.5, 6.5, 1.4),
        ("p", "M13 9 V14.5 M11 12.5 L13 14.5 L15 12.5"),
    ]),
    ("TEXT", "Letter T (Sort by title).", [
        ("p", "M3.5 3.5 H12.5 M8 3.5 V13"),
    ]),
    ("HASH", "Number sign (Sort by track number, Auto track number).", [
        ("p", "M6.25 2.5 L5.25 13.5 M10.75 2.5 L9.75 13.5 M2.5 6 H13.5 M2.5 10 H13.5"),
    ]),
    ("SHUFFLE", "Crossing arrows (Shuffle, Randomize).", [
        ("p", "M1.5 4.5 H3.5 C7 4.5 8 11.5 11.5 11.5 H14"),
        ("p", "M1.5 11.5 H3.5 C7 11.5 8 4.5 11.5 4.5 H14"),
        ("p", "M12 2.5 L14 4.5 L12 6.5 M12 9.5 L14 11.5 L12 13.5"),
    ]),
    ("SMART_SHUFFLE", "Crossing arrows with a spark (Smart shuffle).", [
        ("p", "M5 4.5 C7.6 4.5 8.6 11.5 11.5 11.5 H14"),
        ("p", "M5 11.5 C7.6 11.5 8.6 4.5 11.5 4.5 H14"),
        ("p", "M12 2.5 L14 4.5 L12 6.5 M12 9.5 L14 11.5 L12 13.5"),
        ("f", "M2.75 5.75 L3.3 7.45 L5 8 L3.3 8.55 L2.75 10.25 L2.2 8.55 L0.5 8 L2.2 7.45 Z"),
    ]),
    ("SWAP", "Arrows up and down (Reverse).", [
        ("p", "M5 13.5 V2.5 M2.5 5 L5 2.5 L7.5 5"),
        ("p", "M11 2.5 V13.5 M8.5 11 L11 13.5 L13.5 11"),
    ]),
    ("TAG", "Tag (Quick tags, Tagging).", [
        ("p", "M2.5 3.5 A1 1 0 0 1 3.5 2.5 H8.1 A1 1 0 0 1 8.8 2.8 L13.7 7.7 A1 1 0 0 1 13.7 9.1 L9.1 13.7 A1 1 0 0 1 7.7 13.7 L2.8 8.8 A1 1 0 0 1 2.5 8.1 Z"),
        ("d", 5.6, 5.6, 1.1),
    ]),
    ("TAGS", "Two tags (Bulk tag editor…).", [
        ("p", "M2 3 A1 1 0 0 1 3 2 H7 A1 1 0 0 1 7.7 2.3 L12 6.6 A1 1 0 0 1 12 8 L8 12 A1 1 0 0 1 6.6 12 L2.3 7.7 A1 1 0 0 1 2 7 Z"),
        ("p", "M9.8 2.3 L14.2 6.7 A1 1 0 0 1 14.2 8.1 L9.8 12.5"),
        ("d", 4.9, 4.9, 1),
    ]),
    ("PENCIL", "Pencil (Edit…).", [
        ("p", "M10.5 2.5 A1.4 1.4 0 0 1 12.5 2.5 L13.5 3.5 A1.4 1.4 0 0 1 13.5 5.5 L5.5 13.5 H2.5 V10.5 Z"),
        ("p", "M9 4 L12 7"),
    ]),
    ("RENAME", "Text box with a caret (Rename).", [
        ("r", 1.5, 4.5, 14.5, 11.5, 1.5),
        ("p", "M4.5 8 H8"),
        ("p", "M11 6.5 V9.5"),
    ]),
    # --- View ---------------------------------------------------------------
    ("LAYOUT", "Window with panes (Layout).", [
        ("r", 1.5, 2.5, 14.5, 13.5, 1.5),
        ("p", "M1.5 6 H14.5 M6 6 V13.5"),
    ]),
    ("LAYOUT_CLASSIC", "Window with a side column (Classic layout).", [
        ("r", 1.5, 2.5, 14.5, 13.5, 1.5),
        ("p", "M6 2.5 V13.5 M1.5 8 H6"),
    ]),
    ("LAYOUT_ADVANCED", "Window with a side column and tabs (Advanced layout).", [
        ("r", 1.5, 2.5, 14.5, 13.5, 1.5),
        ("p", "M6 2.5 V13.5 M6 5.5 H14.5"),
        ("p", "M8.5 2.5 V5.5"),
    ]),
    ("LAYOUT_CUSTOM", "Window in four panes (Custom layout).", [
        ("r", 1.5, 2.5, 14.5, 13.5, 1.5),
        ("p", "M8 2.5 V13.5 M1.5 8 H14.5"),
    ]),
    ("SLIDERS", "Two sliders (Customize…).", [
        ("p", "M2 4.5 H3.75 M7.25 4.5 H14"),
        ("c", 5.5, 4.5, 1.75),
        ("p", "M2 11.5 H8.75 M12.25 11.5 H14"),
        ("c", 10.5, 11.5, 1.75),
    ]),
    ("CONTRAST", "Circle, half filled (Theme).", [
        ("c", 8, 8, 6.5),
        ("f", "M8 3 A5 5 0 0 1 8 13 Z"),
    ]),
    ("MONITOR", "Monitor (System theme).", [
        ("r", 1.5, 2.5, 14.5, 11, 1.5),
        ("p", "M8 11 V13.5 M5 13.5 H11"),
    ]),
    ("SUN", "Sun (Light theme).", "sun"),
    ("MOON", "Moon (Dark theme).", [
        ("p", "M13.5 9.6 A6 6 0 1 1 6.4 2.5 A4.8 4.8 0 0 0 13.5 9.6 Z"),
    ]),
    ("LYRICS", "Lines and a note (Lyrics).", [
        ("p", "M2 3.5 H13.5 M2 7 H9 M2 10.5 H6.5"),
        ("c", 10.25, 12.5, 1.75),
        ("p", "M12 12.5 V6.5 L14.5 7.25"),
    ]),
    ("MINI_PLAYER", "Window with a small one (Mini player).", [
        ("r", 1.5, 2.5, 14.5, 13.5, 1.5),
        ("f", "M8.75 8 H11.75 A1 1 0 0 1 12.75 9 V10.5 A1 1 0 0 1 11.75 11.5 H8.75 A1 1 0 0 1 7.75 10.5 V9 A1 1 0 0 1 8.75 8 Z"),
    ]),
    ("WINDOW", "Window (Show Lorem).", [
        ("r", 1.5, 2.5, 14.5, 13.5, 1.5),
        ("p", "M1.5 5.5 H14.5"),
    ]),
    ("TOOLBAR", "Window with a button row (Toolbar).", [
        ("r", 1.5, 2.5, 14.5, 13.5, 1.5),
        ("p", "M1.5 6.5 H14.5"),
        ("d", 4, 4.5, 0.75),
        ("d", 6.5, 4.5, 0.75),
        ("d", 9, 4.5, 0.75),
    ]),
    ("STATUS_BAR", "Window with a status line (Status bar).", [
        ("r", 1.5, 2.5, 14.5, 13.5, 1.5),
        ("p", "M1.5 10 H14.5"),
        ("p", "M4 11.75 H8"),
    ]),
    ("WAVEFORM", "Waveform (Waveform seekbar).", [
        ("p", "M2 7 V9 M4.4 5 V11 M6.8 2.5 V13.5 M9.2 4.5 V11.5 M11.6 6 V10 M14 7 V9"),
    ]),
    ("GRID", "Four tiles (Album grid).", [
        ("r", 2, 2, 7, 7, 1),
        ("r", 9, 2, 14, 7, 1),
        ("r", 2, 9, 7, 14, 1),
        ("r", 9, 9, 14, 14, 1),
    ]),
    ("TILE_SIZE", "A small and a large tile (Tile size).", [
        ("r", 1.5, 8.5, 6, 13, 1),
        ("r", 7.5, 3, 14.5, 10, 1.25),
    ]),
    ("PLAYLISTS", "Window with a list pane (Playlist manager).", [
        ("r", 1.5, 2.5, 14.5, 13.5, 1.5),
        ("p", "M6 2.5 V13.5"),
        ("p", "M3.5 5.5 H4 M3.5 8 H4 M3.5 10.5 H4"),
        ("p", "M8.5 5.5 H12.5 M8.5 8 H12.5 M8.5 10.5 H11"),
    ]),
    ("PIN", "Pushpin (Always on top).", [
        ("p", "M9.6 1.9 L14.1 6.4"),
        ("p", "M10.8 3.1 L7.4 6.5 L4.3 6.9 L9.1 11.7 L9.5 8.6 L12.9 5.2"),
        ("p", "M6.7 9.3 L2 14"),
    ]),
    # --- Playback -----------------------------------------------------------
    ("PLAY", "Triangle (Play).", [
        ("p", "M4.5 2.9 L13 8 L4.5 13.1 Z"),
    ]),
    ("PAUSE", "Two bars (Pause).", [
        ("r", 3.5, 2.5, 6.5, 13.5, 1),
        ("r", 9.5, 2.5, 12.5, 13.5, 1),
    ]),
    ("PLAY_PAUSE", "Triangle and bars (Play/pause).", [
        ("p", "M2 3.4 L8.5 8 L2 12.6 Z"),
        ("p", "M11 3 V13 M14 3 V13"),
    ]),
    ("STOP", "Square (Stop).", [
        ("r", 2.5, 2.5, 13.5, 13.5, 2),
    ]),
    ("PREVIOUS", "Bar and triangle (Previous).", [
        ("p", "M3.5 3 V13"),
        ("p", "M13 3.2 L6 8 L13 12.8 Z"),
    ]),
    ("NEXT", "Triangle and bar (Next).", [
        ("p", "M12.5 3 V13"),
        ("p", "M3 3.2 L10 8 L3 12.8 Z"),
    ]),
    ("REWIND", "Two triangles left (Seek back).", [
        ("p", "M8 3.5 L1.5 8 L8 12.5 Z M14.5 3.5 L8 8 L14.5 12.5 Z"),
    ]),
    ("FAST_FORWARD", "Two triangles right (Seek forward).", [
        ("p", "M1.5 3.5 L8 8 L1.5 12.5 Z M8 3.5 L14.5 8 L8 12.5 Z"),
    ]),
    ("DICE", "Die (Random).", [
        ("r", 2.5, 2.5, 13.5, 13.5, 2),
        ("d", 5.6, 5.6, 1),
        ("d", 8, 8, 1),
        ("d", 10.4, 10.4, 1),
    ]),
    ("REPEAT", "Two arrows in a loop (Order, Repeat playlist).", [
        ("p", "M2.5 7.5 V7 A2.5 2.5 0 0 1 5 4.5 H13.5 M11.5 2.5 L13.5 4.5 L11.5 6.5"),
        ("p", "M13.5 8.5 V9 A2.5 2.5 0 0 1 11 11.5 H2.5 M4.5 9.5 L2.5 11.5 L4.5 13.5"),
    ]),
    ("REPEAT_ONE", "Loop with a 1 (Repeat track).", [
        ("p", "M2.5 7.5 V7 A2.5 2.5 0 0 1 5 4.5 H13.5 M11.5 2.5 L13.5 4.5 L11.5 6.5"),
        ("p", "M13.5 8.5 V9 A2.5 2.5 0 0 1 11 11.5 H2.5 M4.5 9.5 L2.5 11.5 L4.5 13.5"),
        ("p", "M7.4 7.1 L8.4 6.5 V9.5"),
    ]),
    ("ARROW_RIGHT", "Arrow right (Default order).", [
        ("p", "M2 8 H13.5 M10 4.5 L13.5 8 L10 11.5"),
    ]),
    ("ARROW_UP", "Arrow up (Lyrics earlier).", [
        ("p", "M8 13.5 V2.5 M4 6.5 L8 2.5 L12 6.5"),
    ]),
    ("ARROW_DOWN", "Arrow down (Lyrics later).", [
        ("p", "M8 2.5 V13.5 M4 9.5 L8 13.5 L12 9.5"),
    ]),
    ("BROADCAST", "Waves around a dot (Artist radio).", [
        ("d", 8, 8, 1.5),
        ("p", "M5.35 5.35 A3.75 3.75 0 0 0 5.35 10.65 M10.65 5.35 A3.75 3.75 0 0 1 10.65 10.65"),
        ("p", "M3.05 3.05 A7 7 0 0 0 3.05 12.95 M12.95 3.05 A7 7 0 0 1 12.95 12.95"),
    ]),
    ("STOP_AFTER", "Lines ending in a square (Stop after).", [
        ("p", "M2 3.5 H13.5 M2 7 H13.5 M2 10.5 H7"),
        ("r", 9.5, 9.5, 13.5, 13.5, 1),
    ]),
    ("NOTE", "Note (Stop after current, Scan per track).", [
        ("c", 5.5, 12, 2),
        ("p", "M7.5 12 V2.5 L12.5 3.75 V6.5 L7.5 5.25"),
    ]),
    ("QUEUE", "Lines and a play mark (Add to queue, Stop after queue).", [
        ("p", "M2 3.5 H13.5 M2 7 H13.5 M2 10.5 H7.5"),
        ("p", "M10 9.5 L13.75 11.75 L10 14 Z"),
    ]),
    ("WARNING", "Warning triangle (Stop on error).", [
        ("p", "M7.13 2.5 A1 1 0 0 1 8.87 2.5 L14.4 12.5 A1 1 0 0 1 13.53 14 H2.47 A1 1 0 0 1 1.6 12.5 Z"),
        ("p", "M8 6 V9.5"),
        ("d", 8, 11.75, 0.75),
    ]),
    ("LOCATE", "Target (Cursor follows playback).", [
        ("c", 8, 8, 4.5),
        ("p", "M8 1.5 V3.5 M8 12.5 V14.5 M1.5 8 H3.5 M12.5 8 H14.5"),
        ("d", 8, 8, 1.25),
    ]),
    ("TIMER", "Stopwatch (Sleep timer, Span).", [
        ("c", 8, 9, 5.5),
        ("p", "M8 9 V6 M6.5 1.5 H9.5 M8 1.5 V3.5 M12.3 4.7 L13.3 3.7"),
    ]),
    ("BOOKMARK", "Bookmark (Chapters).", [
        ("p", "M4.5 3.5 A1 1 0 0 1 5.5 2.5 H10.5 A1 1 0 0 1 11.5 3.5 V13.5 L8 11 L4.5 13.5 Z"),
    ]),
    ("CHAPTER_NEXT", "Arrow to a bar (Next chapter).", [
        ("p", "M2 8 H10 M7 5 L10 8 L7 11"),
        ("p", "M13.5 3 V13"),
    ]),
    ("CHAPTER_PREV", "Bar and an arrow back (Previous chapter).", [
        ("p", "M14 8 H6 M9 5 L6 8 L9 11"),
        ("p", "M2.5 3 V13"),
    ]),
    ("GAUGE", "Gauge (Speed).", [
        ("p", "M2.8 12.5 A6 6 0 1 1 13.2 12.5"),
        ("p", "M8 10 L10.8 6.2"),
        ("d", 8, 10, 1.25),
    ]),
    ("EQUALIZER", "Three sliders (Equalizer…).", [
        ("p", "M4 2.5 V13.5 M8 2.5 V13.5 M12 2.5 V13.5"),
        ("d", 4, 9.5, 1.6),
        ("d", 8, 5.5, 1.6),
        ("d", 12, 10.5, 1.6),
    ]),
    ("PEQ", "Bell curve (Parametric EQ…).", [
        ("p", "M1.5 11 H3.5 C5.8 11 5.8 4 8 4 C10.2 4 10.2 11 12.5 11 H14.5"),
        ("p", "M1.5 13.5 H14.5"),
    ]),
    ("HEADPHONES", "Headphones (Crossfeed).", [
        ("p", "M2.5 10 V8.5 A5.5 5.5 0 0 1 13.5 8.5 V10"),
        ("r", 1.5, 9.5, 4.5, 14, 1),
        ("r", 11.5, 9.5, 14.5, 14, 1),
    ]),
    ("CHAIN", "Two linked boxes (DSP Manager…).", [
        ("r", 1.5, 2.5, 7, 8, 1.25),
        ("r", 9, 8, 14.5, 13.5, 1.25),
        ("p", "M7 5.25 H10.5 A1.25 1.25 0 0 1 11.75 6.5 V8"),
    ]),
    ("SPEAKER", "Speaker (Output device).", [
        ("p", "M2.5 6 H4.8 L8.5 3 V13 L4.8 10 H2.5 A0.5 0.5 0 0 1 2 9.5 V6.5 A0.5 0.5 0 0 1 2.5 6 Z"),
        ("p", "M10.8 5.6 A3.4 3.4 0 0 1 10.8 10.4 M12.6 3.8 A6 6 0 0 1 12.6 12.2"),
    ]),
    ("LOCK", "Padlock (Exclusive mode).", [
        ("r", 3, 7.5, 13, 14, 1.5),
        ("p", "M5.25 7.5 V5.25 A2.75 2.75 0 0 1 10.75 5.25 V7.5"),
        ("p", "M8 10 V11.5"),
    ]),
    ("SEEK", "Bar with a knob (Seek).", [
        ("p", "M1.5 8 H14.5"),
        ("d", 9.5, 8, 2.25),
    ]),
    ("INTRO_SCAN", "Dashes and a triangle (Intro scan).", [
        ("p", "M1.5 5 H4 M1.5 8 H4 M1.5 11 H4"),
        ("p", "M7 3.5 L13.5 8 L7 12.5 Z"),
    ]),
    ("AB_LOOP", "Brackets around an arrow (A-B loop).", [
        ("p", "M4 2.5 H2.5 V13.5 H4 M12 2.5 H13.5 V13.5 H12"),
        ("p", "M5.5 8 H10.5 M8.5 6 L10.5 8 L8.5 10"),
    ]),
    ("AB_A", "Opening bracket (Set A).", [
        ("p", "M7 2.5 H4.5 V13.5 H7"),
        ("p", "M13.5 8 H8.5 M10.5 6 L8.5 8 L10.5 10"),
    ]),
    ("AB_B", "Closing bracket (Set B and loop).", [
        ("p", "M9 2.5 H11.5 V13.5 H9"),
        ("p", "M2.5 8 H7.5 M5.5 6 L7.5 8 L5.5 10"),
    ]),
    ("AB_CLEAR", "Brackets around a cross (Clear A-B loop).", [
        ("p", "M4 2.5 H2.5 V13.5 H4 M12 2.5 H13.5 V13.5 H12"),
        ("p", "M6 6 L10 10 M10 6 L6 10"),
    ]),
    # --- Library ------------------------------------------------------------
    ("SEARCH", "Magnifier (Search).", [
        ("c", 6.75, 6.75, 4.75),
        ("p", "M10.25 10.25 L14 14"),
    ]),
    ("RADIO", "Radio set (Radio browser…).", [
        ("r", 1.5, 5.5, 14.5, 13.5, 1.5),
        ("p", "M4 5.5 L11.5 2"),
        ("c", 5.25, 9.5, 1.75),
        ("p", "M9.5 8.5 H12 M9.5 10.5 H12"),
    ]),
    ("REFRESH", "Circular arrow (Rescan, Reload).", [
        ("p", "M13.5 8 A5.5 5.5 0 1 1 12.21 4.46"),
        ("p", "M12.21 1.4 V4.46 H9.15"),
    ]),
    ("RESET", "Circular arrow back (Reset).", [
        ("p", "M2.5 8 A5.5 5.5 0 1 0 3.79 4.46"),
        ("p", "M3.79 1.4 V4.46 H6.85"),
    ]),
    ("HEALTH", "Heart with a pulse (Library health center…).", [
        ("p", "M8 13.5 L2.9 8.4 A3 3 0 0 1 8 4.15 A3 3 0 0 1 13.1 8.4 Z"),
        ("p", "M4.6 8.5 H6.4 L7.4 6.6 L8.8 10.4 L9.8 8.5 H11.4"),
    ]),
    ("CHART", "Bar chart (Listening statistics…, Bars).", [
        ("r", 2.5, 8, 5, 13.5, 0.75),
        ("r", 6.75, 3, 9.25, 13.5, 0.75),
        ("r", 11, 5.5, 13.5, 13.5, 0.75),
    ]),
    ("WAND", "Wand with sparks (Smart playlists, New autoplaylist…).", [
        ("p", "M2.5 13.5 L9.5 6.5"),
        ("p", "M11.5 1.5 V4.5 M10 3 H13 M13.5 7.5 V9.5 M12.5 8.5 H14.5 M5.5 2.5 V4 M4.75 3.25 H6.25"),
    ]),
    ("RG", "Level marks around bars (ReplayGain).", [
        ("p", "M1.5 3 H14.5 M1.5 13 H14.5"),
        ("p", "M4 6.5 V9.5 M6.67 5 V11 M9.33 6 V10 M12 5.5 V10.5"),
    ]),
    ("ERASER", "Eraser (Remove ReplayGain, Clear).", [
        ("p", "M9.6 2.9 A1 1 0 0 1 11 2.9 L13.6 5.5 A1 1 0 0 1 13.6 6.9 L7.5 13 H4.6 L2.4 10.8 A1 1 0 0 1 2.4 9.4 Z"),
        ("p", "M6.1 6.4 L10.1 10.4"),
        ("p", "M7.5 13 H13.5"),
    ]),
    ("METRONOME", "Metronome (Analyze BPM and key).", [
        ("p", "M6.6 2.5 A1 1 0 0 1 7.55 1.8 H8.45 A1 1 0 0 1 9.4 2.5 L12.6 12.9 A0.5 0.5 0 0 1 12.1 13.5 H3.9 A0.5 0.5 0 0 1 3.4 12.9 Z"),
        ("p", "M8 10.5 L11.5 3.5"),
        ("d", 9.4, 7.7, 1.1),
        ("p", "M5 10.5 H11"),
    ]),
    ("IMPORT", "Arrow into a tray (Import, Embed).", [
        ("p", "M8 1.5 V9.5 M5 6.5 L8 9.5 L11 6.5"),
        ("p", "M2.5 10.5 V12.5 A1 1 0 0 0 3.5 13.5 H12.5 A1 1 0 0 0 13.5 12.5 V10.5"),
    ]),
    ("EXPORT", "Arrow out of a tray (Export).", [
        ("p", "M8 9.5 V1.5 M5 4.5 L8 1.5 L11 4.5"),
        ("p", "M2.5 10.5 V12.5 A1 1 0 0 0 3.5 13.5 H12.5 A1 1 0 0 0 13.5 12.5 V10.5"),
    ]),
    ("DOWNLOAD", "Arrow down to a line (Check for updates…).", [
        ("p", "M8 2 V10.5 M4.5 7 L8 10.5 L11.5 7"),
        ("p", "M3 13.5 H13"),
    ]),
    ("TEXT_SIZE", "Small and large letter (Font size).", [
        ("p", "M1.5 13.5 L5.5 4.5 L9.5 13.5 M3 10.5 H8"),
        ("p", "M10 13.5 L12.25 8.5 L14.5 13.5 M10.9 11.75 H13.6"),
    ]),
    ("ALIGN_LEFT", "Lines aligned left (Alignment, Left).", [
        ("p", "M2 3.5 H14 M2 6.5 H10 M2 9.5 H14 M2 12.5 H10"),
    ]),
    ("ALIGN_CENTER", "Lines centred (Center).", [
        ("p", "M2 3.5 H14 M4 6.5 H12 M2 9.5 H14 M4 12.5 H12"),
    ]),
    # --- Context menus and the rest -----------------------------------------
    ("INFO", "Information (About Lorem).", [
        ("c", 8, 8, 6.5),
        ("p", "M8 7.25 V11.5"),
        ("d", 8, 5, 0.85),
    ]),
    ("PROPERTIES", "Form with lines (Properties).", [
        ("r", 2, 2, 14, 14, 1.5),
        ("p", "M4.5 5.5 H5 M7 5.5 H11.5 M4.5 8 H5 M7 8 H11.5 M4.5 10.5 H5 M7 10.5 H10"),
    ]),
    ("SEND", "Arrow into a list (Send to playlist).", [
        ("p", "M6.5 3.5 H14 M6.5 7 H14 M9.5 10.5 H14 M9.5 14 H14"),
        ("p", "M1.5 12.25 H7 M5 10.25 L7 12.25 L5 14.25"),
    ]),
    ("PLUS", "Plus (Add to current playlist).", [
        ("p", "M8 2.5 V13.5 M2.5 8 H13.5"),
    ]),
    ("CLOSE", "Cross (Close playlist).", [
        ("p", "M3.5 3.5 L12.5 12.5 M12.5 3.5 L3.5 12.5"),
    ]),
    ("STAR", "Star (Rating).", "star"),
    ("CONVERT", "Two arrows in turn (Convert…).", [
        ("p", "M2.5 5.5 H12.5 M10 3 L12.5 5.5 L10 8"),
        ("p", "M13.5 10.5 H3.5 M6 8 L3.5 10.5 L6 13"),
    ]),
    ("COLUMN_ADD", "Columns with a plus (New custom column…, Add list).", [
        ("p", "M7.5 13.5 H3 A1.5 1.5 0 0 1 1.5 12 V4 A1.5 1.5 0 0 1 3 2.5 H13 A1.5 1.5 0 0 1 14.5 4 V7.5"),
        ("p", "M6 2.5 V13.5 M10.5 2.5 V7.5"),
        ("p", "M12 9.5 V14.5 M9.5 12 H14.5"),
    ]),
    ("COLUMN_REMOVE", "Columns with a minus (Remove list).", [
        ("p", "M7.5 13.5 H3 A1.5 1.5 0 0 1 1.5 12 V4 A1.5 1.5 0 0 1 3 2.5 H13 A1.5 1.5 0 0 1 14.5 4 V7.5"),
        ("p", "M6 2.5 V13.5 M10.5 2.5 V7.5"),
        ("p", "M9.5 12 H14.5"),
    ]),
    ("PEAK", "Bar with a held peak (Peak hold).", [
        ("r", 6, 7, 10, 14, 0.75),
        ("p", "M5 3.5 H11"),
    ]),
    ("RANGE", "Arrows apart (Range).", [
        ("p", "M8 2 V14 M5 5 L8 2 L11 5 M5 11 L8 14 L11 11"),
    ]),
    ("TERMINAL", "Prompt (custom commands).", [
        ("r", 1.5, 2.5, 14.5, 13.5, 1.5),
        ("p", "M4.5 6 L6.75 8.25 L4.5 10.5 M8.5 10.5 H11.5"),
    ]),
]


def num(v):
    v = round(v, 3)
    if v == 0:
        v = 0.0
    s = repr(float(v))
    return s


def tokens(d):
    return re.findall(r"[MLHVCAZmlhvcaz]|-?\d*\.?\d+(?:e-?\d+)?", d)


def arc_to_cubics(x1, y1, rx, ry, phi, fa, fs, x2, y2):
    """SVG arc (endpoint form) -> list of cubic segments (c1, c2, end)."""
    if rx == 0 or ry == 0:
        return [((x1, y1), (x2, y2), (x2, y2))]
    phi = math.radians(phi)
    cp, sp = math.cos(phi), math.sin(phi)
    dx, dy = (x1 - x2) / 2, (y1 - y2) / 2
    x1p = cp * dx + sp * dy
    y1p = -sp * dx + cp * dy
    rx, ry = abs(rx), abs(ry)
    lam = (x1p ** 2) / (rx ** 2) + (y1p ** 2) / (ry ** 2)
    if lam > 1:
        s = math.sqrt(lam)
        rx, ry = rx * s, ry * s
    num_ = rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p
    den = rx * rx * y1p * y1p + ry * ry * x1p * x1p
    coef = math.sqrt(max(0.0, num_ / den)) if den else 0.0
    if fa == fs:
        coef = -coef
    cxp = coef * rx * y1p / ry
    cyp = -coef * ry * x1p / rx
    cx = cp * cxp - sp * cyp + (x1 + x2) / 2
    cy = sp * cxp + cp * cyp + (y1 + y2) / 2

    def ang(ux, uy, vx, vy):
        a = math.atan2(ux * vy - uy * vx, ux * vx + uy * vy)
        return a

    t1 = ang(1, 0, (x1p - cxp) / rx, (y1p - cyp) / ry)
    dt = ang((x1p - cxp) / rx, (y1p - cyp) / ry, (-x1p - cxp) / rx, (-y1p - cyp) / ry)
    if not fs and dt > 0:
        dt -= 2 * math.pi
    elif fs and dt < 0:
        dt += 2 * math.pi
    n = max(1, int(math.ceil(abs(dt) / (math.pi / 2) - 1e-9)))
    seg = dt / n
    k = 4 / 3 * math.tan(seg / 4)
    out = []
    t = t1
    for _ in range(n):
        ca, sa = math.cos(t), math.sin(t)
        cb, sb = math.cos(t + seg), math.sin(t + seg)

        def pt(c, s):
            x = rx * c
            y = ry * s
            return (cp * x - sp * y + cx, sp * x + cp * y + cy)

        p0 = pt(ca, sa)
        p3 = pt(cb, sb)
        d0 = (-rx * sa, ry * ca)
        d3 = (-rx * sb, ry * cb)
        c1 = (p0[0] + k * (cp * d0[0] - sp * d0[1]), p0[1] + k * (sp * d0[0] + cp * d0[1]))
        c2 = (p3[0] - k * (cp * d3[0] - sp * d3[1]), p3[1] - k * (sp * d3[0] + cp * d3[1]))
        out.append((c1, c2, p3))
        t += seg
    return out


def parse(d):
    """SVG path -> PathCmd list of ('M', x, y) / ('L', x, y) / ('C', ...) / ('Z',)."""
    tk = tokens(d)
    i = 0
    cmds = []
    x = y = 0.0
    sx = sy = 0.0
    cmd = None

    def take():
        nonlocal i
        v = float(tk[i])
        i += 1
        return v

    while i < len(tk):
        if re.match(r"[A-Za-z]", tk[i]):
            cmd = tk[i]
            i += 1
            if cmd in "Zz":
                cmds.append(("Z",))
                x, y = sx, sy
                continue
        rel = cmd.islower()
        c = cmd.upper()
        if c == "M":
            nx, ny = take(), take()
            if rel:
                nx, ny = x + nx, y + ny
            x, y = nx, ny
            sx, sy = x, y
            cmds.append(("M", x, y))
            cmd = "l" if rel else "L"
        elif c == "L":
            nx, ny = take(), take()
            if rel:
                nx, ny = x + nx, y + ny
            x, y = nx, ny
            cmds.append(("L", x, y))
        elif c == "H":
            nx = take()
            x = x + nx if rel else nx
            cmds.append(("L", x, y))
        elif c == "V":
            ny = take()
            y = y + ny if rel else ny
            cmds.append(("L", x, y))
        elif c == "C":
            v = [take() for _ in range(6)]
            if rel:
                v = [v[0] + x, v[1] + y, v[2] + x, v[3] + y, v[4] + x, v[5] + y]
            cmds.append(("C", *v))
            x, y = v[4], v[5]
        elif c == "A":
            rx, ry, phi, fa, fs, nx, ny = [take() for _ in range(7)]
            if rel:
                nx, ny = x + nx, y + ny
            for c1, c2, p in arc_to_cubics(x, y, rx, ry, phi, int(fa), int(fs), nx, ny):
                cmds.append(("C", c1[0], c1[1], c2[0], c2[1], p[0], p[1]))
            x, y = nx, ny
        else:
            raise ValueError(f"unsupported command {cmd} in {d}")
    return cmds


def rrect(x0, y0, x1, y1, r):
    return (f"M{x0 + r} {y0} H{x1 - r} A{r} {r} 0 0 1 {x1} {y0 + r} V{y1 - r} "
            f"A{r} {r} 0 0 1 {x1 - r} {y1} H{x0 + r} A{r} {r} 0 0 1 {x0} {y1 - r} "
            f"V{y0 + r} A{r} {r} 0 0 1 {x0 + r} {y0} Z")


def gear():
    pts = []
    teeth = 8
    r_out, r_in = 6.6, 4.9
    for k in range(teeth):
        a = k * 2 * math.pi / teeth
        for da, r in ((-0.30, r_in), (-0.17, r_out), (0.17, r_out), (0.30, r_in)):
            pts.append((8 + r * math.cos(a + da), 8 + r * math.sin(a + da)))
    d = "M" + " L".join(f"{px:.3f} {py:.3f}" for px, py in pts) + " Z"
    return [("p", d), ("c", 8, 8, 2.1)]


def sun():
    els = [("c", 8, 8, 2.75)]
    parts = []
    for k in range(8):
        a = k * math.pi / 4
        c, s = math.cos(a), math.sin(a)
        parts.append(f"M{8 + 4.75 * c:.3f} {8 + 4.75 * s:.3f} L{8 + 6.5 * c:.3f} {8 + 6.5 * s:.3f}")
    els.append(("p", " ".join(parts)))
    return els


def star():
    pts = []
    for k in range(10):
        a = -math.pi / 2 + k * math.pi / 5
        r = 6.6 if k % 2 == 0 else 2.75
        pts.append((8 + r * math.cos(a), 8.6 + r * math.sin(a)))
    d = "M" + " L".join(f"{px:.3f} {py:.3f}" for px, py in pts) + " Z"
    return [("p", d)]


def shapes(spec):
    if spec == "gear":
        spec = gear()
    elif spec == "sun":
        spec = sun()
    elif spec == "star":
        spec = star()
    out = []
    for el in spec:
        kind = el[0]
        if kind in ("p", "f", "r"):
            d = rrect(*el[1:]) if kind == "r" else el[1]
            cmds = parse(d)
            body = ", ".join(
                {"M": lambda c: f"Move({num(c[1])}, {num(c[2])})",
                 "L": lambda c: f"Line({num(c[1])}, {num(c[2])})",
                 "C": lambda c: "Cubic(" + ", ".join(num(v) for v in c[1:]) + ")",
                 "Z": lambda c: "Close"}[c[0]](c)
                for c in cmds
            )
            variant = "Path" if kind == "f" else "Line"
            stroke = "0.0" if kind == "f" else num(STROKE)
            out.append(f"    Shape::{variant} {{\n        cmds: &[{body}],\n        stroke: {stroke},\n    }},")
        elif kind == "c":
            _, cx, cy, r = el
            out.append(f"    Shape::Circle {{\n        cx: {num(cx)},\n        cy: {num(cy)},\n        r: {num(r)},\n        stroke: {num(STROKE)},\n    }},")
        elif kind == "d":
            _, cx, cy, r = el
            out.append(f"    Shape::Circle {{\n        cx: {num(cx)},\n        cy: {num(cy)},\n        r: {num(r)},\n        stroke: 0.0,\n    }},")
        else:
            raise ValueError(kind)
    return out


def main():
    # UTF-8 and LF whatever the console uses (the file has × and …).
    sys.stdout.reconfigure(encoding="utf-8", newline="\n")
    w = sys.stdout.write
    w("//! Menu icons (Faz 49): line art on the 16×16 grid of [`super::icons`],\n")
    w(f"//! stroked {num(STROKE)} wide with round caps and joins. Generated by\n")
    w("//! `scripts/menu-icons.py` (`python -I scripts/menu-icons.py >\n")
    w("//! src/ui/menu_icons.rs`, then `cargo fmt --all`); edit the script, not this file.\n\n")
    w("use crate::sys::d2d::PathCmd::{Close, Cubic, Line, Move};\n")
    w("use crate::sys::d2d::Shape;\n\n")
    names = []
    for name, doc, spec in ICONS:
        names.append(name)
        w(f"/// {doc}\n")
        w(f"pub const {name}: &[Shape] = &[\n")
        w("\n".join(shapes(spec)))
        w("\n];\n\n")
    w("/// Every icon with its name, in the order above (the icon sheet, tests).\n")
    w(f"pub const ALL: [(&str, &[Shape]); {len(names)}] = [\n")
    for n in names:
        w(f"    (\"{n.lower()}\", {n}),\n")
    w("];\n")


if __name__ == "__main__":
    main()

//! Playlist view: column header, grouped rows, focus, scrollbar (§7.4–§7.6).

use std::borrow::Cow;

use crate::app::model::{Model, PlayStatus};
use crate::geom::{px, Color, Rect};
use crate::library::track::TrackInfo;
use crate::playlist::columns::{self, ColumnAlign, CustomColumns};
use crate::playlist::groups::{RowAt, Span};
use crate::sys::d2d::{Align, PixelImage, TextStyle};
use crate::ui::draw::{list_font, Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::icons;
use crate::ui::state::ListCache;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Col {
    Mark,
    Number,
    Title,
    Artist,
    Album,
    Duration,
    AlbumArtist,
    Date,
    Genre,
    Disc,
    Codec,
    Bitrate,
    SampleRate,
    Rating,
    PlayCount,
    LastPlayed,
    FileName,
    Path,
    /// Tempo, rounded (Faz 44).
    Bpm,
    /// Musical key in the chosen notation (Faz 44).
    Key,
    /// True peak and loudness range of the track and its album (Faz 46).
    TruePeak,
    Lra,
    AlbumTruePeak,
    AlbumLra,
    /// A user-defined column (Faz 19), by id: its name, template and alignment
    /// come from [`CustomColumns`].
    Custom(u32),
}

impl Col {
    /// Optional columns offered in the header context menu (§15 "Sütunlar").
    pub const OPTIONAL: [Col; 18] = [
        Col::AlbumArtist,
        Col::Date,
        Col::Genre,
        Col::Disc,
        Col::Codec,
        Col::Bitrate,
        Col::SampleRate,
        Col::Rating,
        Col::PlayCount,
        Col::LastPlayed,
        Col::FileName,
        Col::Path,
        Col::Bpm,
        Col::Key,
        Col::TruePeak,
        Col::Lra,
        Col::AlbumTruePeak,
        Col::AlbumLra,
    ];

    /// Header text in the current language (`#` is the same everywhere).
    pub fn label(self) -> &'static str {
        match self {
            Col::Mark => "",
            Col::Number => "#",
            Col::Title => crate::t!("list.col_title"),
            Col::Artist => crate::t!("list.col_artist"),
            Col::Album => crate::t!("list.col_album"),
            Col::Duration => crate::t!("list.col_duration"),
            Col::AlbumArtist => crate::t!("list.col_album_artist"),
            Col::Date => crate::t!("list.col_date"),
            Col::Genre => crate::t!("list.col_genre"),
            Col::Disc => crate::t!("list.col_disc"),
            Col::Codec => crate::t!("list.col_codec"),
            Col::Bitrate => crate::t!("list.col_bitrate"),
            Col::SampleRate => crate::t!("list.col_sample_rate"),
            Col::Rating => crate::t!("list.col_rating"),
            Col::PlayCount => crate::t!("list.col_play_count"),
            Col::LastPlayed => crate::t!("list.col_last_played"),
            Col::FileName => crate::t!("list.col_file_name"),
            Col::Path => crate::t!("list.col_path"),
            Col::Bpm => crate::t!("list.col_bpm"),
            Col::Key => crate::t!("list.col_key"),
            Col::TruePeak => crate::t!("list.col_true_peak"),
            Col::Lra => crate::t!("list.col_lra"),
            Col::AlbumTruePeak => crate::t!("list.col_album_true_peak"),
            Col::AlbumLra => crate::t!("list.col_album_lra"),
            // Named by the user: see [`col_label`].
            Col::Custom(_) => "",
        }
    }

    /// The key layouts and sort states are saved with: `custom:<id>` for a
    /// user-defined column.
    pub fn key(self) -> Cow<'static, str> {
        Cow::Borrowed(match self {
            Col::Mark => "mark",
            Col::Number => "tracknumber",
            Col::Title => "title",
            Col::Artist => "artist",
            Col::Album => "album",
            Col::Duration => "duration",
            Col::AlbumArtist => "album_artist",
            Col::Date => "date",
            Col::Genre => "genre",
            Col::Disc => "disc",
            Col::Codec => "codec",
            Col::Bitrate => "bitrate",
            Col::SampleRate => "samplerate",
            Col::Rating => "rating",
            Col::PlayCount => "playcount",
            Col::LastPlayed => "last_played",
            Col::FileName => "filename",
            Col::Path => "path",
            Col::Bpm => "bpm",
            Col::Key => "key",
            Col::TruePeak => "true_peak",
            Col::Lra => "lra",
            Col::AlbumTruePeak => "album_true_peak",
            Col::AlbumLra => "album_lra",
            Col::Custom(id) => return Cow::Owned(columns::key_of(id)),
        })
    }

    /// The column of a saved key; a user-defined column is not checked against
    /// the defined ones.
    pub fn from_key(k: &str) -> Option<Col> {
        if let Some(id) = columns::id_of_key(k) {
            return Some(Col::Custom(id));
        }
        [
            Col::Mark,
            Col::Number,
            Col::Title,
            Col::Artist,
            Col::Album,
            Col::Duration,
        ]
        .into_iter()
        .chain(Col::OPTIONAL)
        .find(|c| c.key() == k)
    }

    pub fn is_custom(self) -> bool {
        matches!(self, Col::Custom(_))
    }

    pub fn align(self) -> Align {
        match self {
            Col::Number
            | Col::Duration
            | Col::Bitrate
            | Col::SampleRate
            | Col::PlayCount
            | Col::Bpm
            | Col::TruePeak
            | Col::Lra
            | Col::AlbumTruePeak
            | Col::AlbumLra => Align::Right,
            Col::Mark => Align::Center,
            _ => Align::Left,
        }
    }

    /// Numbers use tabular figures (§7.2).
    pub fn tnum(self) -> bool {
        matches!(
            self,
            Col::Number
                | Col::Duration
                | Col::Bitrate
                | Col::SampleRate
                | Col::PlayCount
                | Col::Disc
                | Col::LastPlayed
                | Col::Date
                | Col::Bpm
                | Col::TruePeak
                | Col::Lra
                | Col::AlbumTruePeak
                | Col::AlbumLra
        )
    }

    pub fn default_width(self) -> i32 {
        match self {
            Col::Mark => 20,
            Col::Number => 36,
            Col::Title => 120,
            Col::Artist => 200,
            Col::Album => 240,
            Col::Duration => 64,
            Col::Disc => 40,
            Col::Rating => 80,
            Col::PlayCount | Col::Bitrate | Col::Codec => 64,
            Col::Bpm => 48,
            Col::Key => 90,
            Col::TruePeak | Col::AlbumTruePeak => 96,
            Col::Lra | Col::AlbumLra => 72,
            Col::SampleRate => 80,
            Col::Date => 64,
            Col::LastPlayed => 120,
            Col::Path => 300,
            _ => 150,
        }
    }
}

/// Header text of `col`; a user-defined column's name ("" once it is gone).
pub fn col_label(col: Col, custom: &CustomColumns) -> &str {
    match col {
        Col::Custom(id) => custom.get(id).map_or("", |c| c.def.name.as_str()),
        _ => col.label(),
    }
}

/// Alignment of `col`, a user-defined column's included.
pub fn col_align(col: Col, custom: &CustomColumns) -> Align {
    match col {
        Col::Custom(id) => match custom.get(id).map(|c| c.def.align) {
            Some(ColumnAlign::Right) => Align::Right,
            Some(ColumnAlign::Center) => Align::Center,
            _ => Align::Left,
        },
        _ => col.align(),
    }
}

/// Tabular figures: the numeric columns and right-aligned user-defined ones.
pub fn col_tnum(col: Col, custom: &CustomColumns) -> bool {
    match col {
        Col::Custom(_) => col_align(col, custom) == Align::Right,
        _ => col.tnum(),
    }
}

/// [`cell_text`] for any column: a user-defined column evaluates its template.
pub fn cell_text_with(col: Col, t: &TrackInfo, custom: &CustomColumns) -> String {
    match col {
        Col::Custom(id) => custom
            .get(id)
            .map(|c| c.text(&crate::ui::fmt::TrackFields(t)))
            .unwrap_or_default(),
        _ => cell_text(col, t),
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ColumnSpec {
    pub col: Col,
    /// Width at 96 DPI; for Title the minimum width (Title takes the rest).
    pub width: i32,
}

pub fn columns_a() -> Vec<ColumnSpec> {
    [
        (Col::Mark, 20),
        (Col::Number, 36),
        (Col::Title, 120),
        (Col::Artist, 200),
        (Col::Album, 240),
        (Col::Duration, 64),
    ]
    .into_iter()
    .map(|(col, width)| ColumnSpec { col, width })
    .collect()
}

pub fn columns_b() -> Vec<ColumnSpec> {
    [
        (Col::Mark, 20),
        (Col::Number, 32),
        (Col::Title, 120),
        (Col::Artist, 150),
        (Col::Album, 170),
        (Col::Duration, 56),
    ]
    .into_iter()
    .map(|(col, width)| ColumnSpec { col, width })
    .collect()
}

/// Column x-ranges inside `header`: Title takes the remaining width (at least
/// 120). When the columns do not fit, the wide text columns (wider than 80)
/// give up width first, in proportion to what they have above 60, then Title,
/// down to 60 too; the narrow ones (#, Duration…) keep theirs. Without this
/// Duration fell off the right edge of the smallest window (Faz 50).
pub fn layout_columns(header: Rect, cols: &[ColumnSpec], scale: f32) -> Vec<(Col, Rect)> {
    let floor = px(60, scale);
    let mut w: Vec<i32> = cols
        .iter()
        .map(|c| {
            if c.col == Col::Title {
                px(c.width.max(120), scale)
            } else {
                px(c.width, scale)
            }
        })
        .collect();
    let title = cols.iter().position(|c| c.col == Col::Title);
    let total: i32 = w.iter().sum();
    if total <= header.w {
        if let Some(i) = title {
            w[i] += header.w - total;
        }
    } else {
        let mut deficit = total - header.w;
        let wide: Vec<usize> = (0..cols.len())
            .filter(|&i| cols[i].col != Col::Title && cols[i].width > 80 && w[i] > floor)
            .collect();
        let room: i32 = wide.iter().map(|&i| w[i] - floor).sum();
        if room > 0 {
            let take = deficit.min(room);
            let mut taken = 0;
            for (k, &i) in wide.iter().enumerate() {
                let r = w[i] - floor;
                let t = if k + 1 == wide.len() {
                    take - taken
                } else {
                    (i64::from(take) * i64::from(r) / i64::from(room)) as i32
                };
                let t = t.min(r);
                w[i] -= t;
                taken += t;
            }
            deficit -= taken;
        }
        if let Some(i) = title {
            w[i] -= deficit.min((w[i] - floor).max(0));
        }
    }
    let mut x = header.x;
    cols.iter()
        .zip(w)
        .map(|(c, w)| {
            let r = Rect::new(x, header.y, w, header.h);
            x += w;
            (c.col, r)
        })
        .collect()
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum GroupStyle {
    /// 22 px text header with a trailing line.
    A,
    /// 40 px header with a 32×32 cover and two lines.
    B,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ListStyle {
    pub group: GroupStyle,
    pub scrollbar_w: i32,
    /// Thin B scrollbar (6 px thumb, 3 px margins) vs the A scrollbar.
    pub thin_scrollbar: bool,
    /// `#` and Duration use `text.secondary` (B always, A in the dark theme).
    pub secondary_numbers: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum ScrollState {
    #[default]
    Normal,
    Hover,
    Drag,
}

pub struct ListView<'a> {
    pub model: &'a Model,
    pub playlist: usize,
    pub cache: &'a ListCache,
    pub cols: &'a [ColumnSpec],
    pub style: ListStyle,
    /// List pane has focus (active selection colours, focus rectangle).
    pub active: bool,
    pub hover_row: Option<usize>,
    pub header_hover: Option<usize>,
    pub header_pressed: Option<usize>,
    pub sort: Option<(Col, bool)>,
    /// The user-defined columns `cols` may show.
    pub custom: &'a CustomColumns,
    pub scroll: ScrollState,
    /// Drag-and-drop insertion line before this item index (2 px accent).
    pub insert_mark: Option<usize>,
    /// Column drag: insertion line before this column index (2 px accent).
    pub header_insert: Option<usize>,
    pub art: &'a dyn Fn(u64) -> Option<&'a PixelImage>,
}

pub fn draw_header(cx: &Ctx, header: Rect, v: &ListView) {
    let t = cx.t;
    cx.c.fill(header, t.header_bg);
    cx.c.hline(header.x, header.bottom() - 1, header.w, t.line_header);
    cx.c.push_clip(header);
    let pad = cx.px(6);
    for (i, (col, r)) in layout_columns(header, v.cols, cx.s).into_iter().enumerate() {
        if r.x >= header.right() {
            break;
        }
        let cell = Rect::new(r.x, r.y, r.w, r.h - 1);
        let hover = v.header_hover == Some(i);
        let pressed = v.header_pressed == Some(i);
        if pressed {
            cx.c.fill(cell, t.pressed);
        } else if hover {
            cx.c.fill(cell, t.header_hover);
        }
        let color = if hover && t.dark {
            t.header_hover_text
        } else {
            t.text_header
        };
        let align = col_align(col, v.custom);
        // Right-aligned labels may use the left padding (B: "Duration" in 56 px).
        let lead = if align == Align::Right { cx.px(2) } else { pad };
        // A column running past the header is cut at its edge (with an ellipsis).
        let right = (r.right() - pad).min(header.right() - pad);
        let mut text_r = Rect::new(r.x + lead, r.y, (right - r.x - lead).max(0), r.h - 1);
        if let Some((sc, desc)) = v.sort {
            if sc == col && col != Col::Mark {
                let aw = cx.px(7);
                let ah = cx.px(4);
                let ax = r.right() - pad - aw;
                let ay = r.y + (r.h - 1 - ah) / 2;
                let shape = if desc {
                    icons::SORT_DESC
                } else {
                    icons::SORT_ASC
                };
                cx.c.shapes(shape, ax as f32, ay as f32, cx.s, t.text_header);
                text_r.w = (text_r.w - aw - cx.px(4)).max(0);
            }
        }
        let style = cx.style(color).align(align);
        cx.c.text(col_label(col, v.custom), text_r, &style);
        cx.c.vline(r.right() - 1, r.y, r.h - 1, t.line_header);
    }
    if let Some(at) = v.header_insert {
        let cols = layout_columns(header, v.cols, cx.s);
        let x = match cols.get(at) {
            Some((_, r)) => r.x,
            None => cols.last().map(|(_, r)| r.right()).unwrap_or(header.x),
        };
        cx.c.fill(Rect::new(x - 1, header.y, 2, header.h), t.accent);
    }
    cx.c.pop_clip();
}

struct RowColors {
    bg: Option<Color>,
    text: Color,
    secondary: Color,
    mark: Color,
    weight: u16,
}

fn row_colors(cx: &Ctx, v: &ListView, selected: bool, playing: bool, hover: bool) -> RowColors {
    let t = cx.t;
    let secondary_normal = if v.style.secondary_numbers {
        t.text_secondary
    } else {
        t.text
    };
    if selected && v.active {
        let text = if playing && t.dark {
            t.nowplaying_text
        } else {
            t.selection_text
        };
        return RowColors {
            bg: Some(t.selection),
            text,
            secondary: text,
            mark: if t.dark { t.accent } else { t.selection_text },
            weight: if playing { W_SEMIBOLD } else { W_REGULAR },
        };
    }
    if selected {
        let text = if playing { t.nowplaying_text } else { t.text };
        // Secondary numbers take the row's text colour on the inactive
        // selection: `text.secondary` there is under 4.5:1 in the dark theme.
        return RowColors {
            bg: Some(t.selection_inactive),
            text,
            secondary: text,
            mark: t.accent,
            weight: if playing { W_SEMIBOLD } else { W_REGULAR },
        };
    }
    if playing {
        return RowColors {
            bg: t.nowplaying_bg,
            text: t.nowplaying_text,
            secondary: t.nowplaying_text,
            mark: t.accent,
            weight: W_SEMIBOLD,
        };
    }
    RowColors {
        bg: if hover { Some(t.hover_row) } else { None },
        text: t.text,
        secondary: secondary_normal,
        mark: t.accent,
        weight: W_REGULAR,
    }
}

/// Cell text of a track column.
pub fn cell_text(col: Col, t: &TrackInfo) -> String {
    let mut buf = String::new();
    cell_str(col, t, &mut buf).to_string()
}

/// [`cell_text`] without allocating: the text is the track's own field, or written
/// into `buf` (numbers, durations, stars, dates), which one row after another reuse.
pub fn cell_str<'a>(col: Col, t: &'a TrackInfo, buf: &'a mut String) -> &'a str {
    use std::fmt::Write;
    buf.clear();
    let num = |buf: &'a mut String, n: u32| -> &'a str {
        if n != 0 {
            let _ = write!(buf, "{n}");
        }
        buf.as_str()
    };
    match col {
        Col::Mark => "",
        Col::Number => num(buf, t.track_no),
        Col::Title => t.title_or_file_name(),
        Col::Artist => &t.artist,
        Col::Album => &t.album,
        Col::Duration => {
            if t.is_stream() || t.duration_ms == 0 {
                "\u{2014}"
            } else {
                push_duration(buf, t.duration_ms);
                buf.as_str()
            }
        }
        Col::AlbumArtist => t.album_artist_or_artist(),
        Col::Date => &t.date,
        Col::Genre => &t.genre,
        Col::Disc => num(buf, t.disc_no),
        Col::Codec => &t.codec,
        Col::Bitrate => num(buf, t.bitrate),
        Col::SampleRate => num(buf, t.samplerate),
        Col::Rating => {
            push_stars(buf, t.rating);
            buf.as_str()
        }
        Col::PlayCount => num(buf, t.play_count),
        Col::LastPlayed => {
            push_unix_date(buf, t.last_played);
            buf.as_str()
        }
        Col::FileName => t.file_name(),
        Col::Path => &t.path,
        Col::Bpm => {
            if let Some(b) = t.bpm_shown() {
                let _ = write!(buf, "{b}");
            }
            buf.as_str()
        }
        Col::Key => {
            if !t.key.is_empty() {
                buf.push_str(&crate::library::musickey::shown(&t.key));
            }
            buf.as_str()
        }
        Col::TruePeak | Col::Lra | Col::AlbumTruePeak | Col::AlbumLra => {
            if let Some(v) = t.field(&col.key()) {
                buf.push_str(&v);
            }
            buf.as_str()
        }
        // Needs the definitions: see [`cell_text_with`].
        Col::Custom(_) => "",
    }
}

/// [`format_duration`] appended to `out`.
fn push_duration(out: &mut String, ms: u64) {
    use std::fmt::Write;
    let total = ms / 1000;
    let (hours, minutes, seconds) = (total / 3600, (total / 60) % 60, total % 60);
    let _ = if hours > 0 {
        write!(out, "{hours}:{minutes:02}:{seconds:02}")
    } else {
        write!(out, "{minutes}:{seconds:02}")
    };
}

/// `★★★☆☆` (U+2605 / U+2606); empty when unrated.
pub fn rating_stars(r: u8) -> String {
    let mut s = String::new();
    push_stars(&mut s, r);
    s
}

fn push_stars(out: &mut String, r: u8) {
    if r == 0 {
        return;
    }
    let r = r.min(5) as usize;
    for i in 0..5 {
        out.push(if i < r { '\u{2605}' } else { '\u{2606}' });
    }
}

/// `YYYY-MM-DD HH:MM` (UTC) or empty.
pub fn format_unix_date(ts: i64) -> String {
    let mut s = String::new();
    push_unix_date(&mut s, ts);
    s
}

fn push_unix_date(out: &mut String, ts: i64) {
    use std::fmt::Write;
    if ts <= 0 {
        return;
    }
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    // Civil-from-days (H. Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    let _ = write!(
        out,
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        secs / 3600,
        (secs / 60) % 60
    );
}

/// Draws the rows area (and the empty-playlist hint) of the active playlist.
pub fn draw_rows(cx: &Ctx, rows: Rect, v: &ListView) {
    let t = cx.t;
    cx.c.fill(rows, t.surface);
    let Some(p) = v.model.playlists.get(v.playlist) else {
        return;
    };
    if p.is_empty() {
        draw_empty_hint(cx, rows);
        return;
    }
    let groups = &v.cache.groups;
    let scroll = p.scroll_y.max(0) as u64;
    let header_cols = layout_columns(Rect::new(rows.x, rows.y, rows.w, 0), v.cols, cx.s);
    let pad = cx.px(6);
    // Cell texts that are not a track field (numbers, times) go through one buffer.
    let mut buf = String::new();
    cx.c.push_clip(rows);
    for vr in groups.visible(scroll, scroll + rows.h as u64) {
        let y = rows.y + (vr.y as i64 - scroll as i64) as i32;
        match vr.kind {
            RowAt::Header(g) => {
                let Some(span) = groups.spans.get(g) else {
                    continue;
                };
                let r = Rect::new(rows.x, y, rows.w, groups.header_h as i32);
                match v.style.group {
                    GroupStyle::A => draw_group_a(cx, r, v.cache.titles.get(g)),
                    GroupStyle::B => draw_group_b(cx, r, v, span, v.cache.titles.get(g)),
                }
            }
            RowAt::Item(i) => {
                let r = Rect::new(rows.x, y, rows.w, groups.row_h as i32);
                draw_item(cx, r, v, i, &header_cols, pad, &mut buf);
            }
        }
    }
    if let Some(at) = v.insert_mark {
        let y = match groups.item_y(at) {
            Some(y) => y as i64,
            None => groups.total_height() as i64,
        };
        let sy = rows.y + (y - scroll as i64) as i32 - 1;
        cx.c.fill(Rect::new(rows.x, sy, rows.w, 2), t.accent);
    }
    cx.c.pop_clip();
}

fn draw_empty_hint(cx: &Ctx, rows: Rect) {
    let t = cx.t;
    let line = cx.px(16);
    let gap = cx.px(4);
    // The hint wraps in a narrow list (Faz 50: it was cut off at 800 px).
    let pad = cx.px(16);
    let hint = crate::util::text::wrap(crate::t!("list.empty_hint"), rows.w - 2 * pad, |s| {
        cx.measure(s, W_REGULAR)
    });
    let block = line * (1 + hint.len() as i32) + gap;
    let top = rows.y + (rows.h - cx.px(60) - block) / 2;
    let r1 = Rect::new(rows.x, top, rows.w, line);
    cx.c.text(
        crate::t!("list.empty"),
        r1,
        &cx.style_w(t.text, W_SEMIBOLD).align(Align::Center),
    );
    for (i, text) in hint.iter().enumerate() {
        let r = Rect::new(rows.x, top + line + gap + i as i32 * line, rows.w, line);
        cx.c.text(text, r, &cx.style(t.text_secondary).align(Align::Center));
    }
}

/// Text of the playlist rows: the playlist font (Faz 42; the interface font
/// by default).
fn list_style(cx: &Ctx, color: Color, weight: u16) -> TextStyle {
    TextStyle::new(list_font(cx.s, weight), color)
}

fn draw_group_a(cx: &Ctx, r: Rect, title: Option<&String>) {
    let t = cx.t;
    let top = cx.px(3);
    let text_r = Rect::new(r.x + cx.px(6), r.y + top, r.w - cx.px(6), r.h - top);
    let text = title.map(|s| s.as_str()).unwrap_or("");
    let style = list_style(cx, t.group_text, W_SEMIBOLD);
    cx.c.text(text, text_r, &style);
    let tw = cx.c.measure(text, list_font(cx.s, W_SEMIBOLD)).ceil() as i32;
    let lx = text_r.x + tw + cx.px(8);
    let ly = text_r.y + text_r.h / 2;
    if lx < r.right() {
        cx.c.hline(lx, ly, r.right() - lx, t.line);
    }
}

fn draw_group_b(cx: &Ctx, r: Rect, v: &ListView, span: &Span, title: Option<&String>) {
    let t = cx.t;
    cx.c.hline(r.x, r.y, r.w, t.line_soft);
    let pad = cx.px(8);
    let cover = cx.px(32);
    let cy = r.y + (r.h - cover) / 2;
    let cover_r = Rect::new(r.x + pad, cy, cover, cover);
    let p = v.model.playlists.get(v.playlist);
    let first = p
        .and_then(|p| p.items.get(span.first as usize))
        .and_then(|id| v.model.track(*id));
    match first.and_then(|tr| (v.art)(tr.art_key)) {
        Some(img) => cx.c.image(img, cover_r),
        None => {
            cx.c.fill(cover_r, t.chrome_bg);
            cx.c.frame(cover_r, t.line, 1);
        }
    }
    let tx = cover_r.right() + pad;
    let tw = (r.right() - pad - tx).max(0);
    let line = crate::geom::pxf(16.0 * crate::sys::fonts::playlist_factor(), cx.s);
    let cy = r.y + (r.h - 2 * line).max(0) / 2;
    let l1 = Rect::new(tx, cy, tw, line);
    let l2 = Rect::new(tx, cy + line, tw, line);
    cx.c.text(
        title.map(|s| s.as_str()).unwrap_or(""),
        l1,
        &list_style(cx, t.group_text, W_SEMIBOLD),
    );
    if let (Some(p), Some(first)) = (p, first) {
        let start = span.first as usize;
        let end = start + span.len as usize;
        let total: u64 = p
            .items
            .get(start..end.min(p.items.len()))
            .unwrap_or(&[])
            .iter()
            .filter_map(|id| v.model.track(*id))
            .map(|t| t.duration_ms)
            .sum();
        // `genre · codec · N tracks · m:ss`, the empty ones left out.
        let mut line = String::with_capacity(64);
        for part in [first.genre.as_str(), first.codec.as_str()] {
            if !part.is_empty() {
                line.push_str(part);
                line.push_str(" \u{00B7} ");
            }
        }
        line.push_str(&crate::tn!("common.tracks", span.len));
        line.push_str(" \u{00B7} ");
        push_duration(&mut line, total);
        cx.c.text(
            &line,
            l2,
            &list_style(cx, t.text_secondary, W_REGULAR).tnum(true),
        );
    }
}

fn draw_item(
    cx: &Ctx,
    r: Rect,
    v: &ListView,
    i: usize,
    cols: &[(Col, Rect)],
    pad: i32,
    buf: &mut String,
) {
    let t = cx.t;
    let Some(p) = v.model.playlists.get(v.playlist) else {
        return;
    };
    let Some(id) = p.items.get(i) else {
        return;
    };
    // A row whose track is not there yet (Library search reads rows as they are
    // shown) still shows its selection and focus.
    let track = v.model.track(*id);
    let selected = p.is_selected(i);
    let playing = v.model.is_playing_item(v.playlist, i);
    let hover = v.hover_row == Some(i);
    let c = row_colors(cx, v, selected, playing, hover);
    if let Some(bg) = c.bg {
        cx.c.fill(r, bg);
    } else if let Some(alt) = t.alt_row.filter(|_| i % 2 == 1) {
        // Faz 42: a scheme's alternate rows.
        cx.c.fill(r, alt);
    }
    if v.active && p.focus == Some(i) {
        let f = r.inset_all(1);
        if t.focus_dotted {
            let fc = if selected {
                t.focus_on_selection
            } else {
                t.focus
            };
            cx.c.dotted_frame(f, fc);
        } else {
            cx.c.frame(f, t.accent, 1);
        }
    }
    let Some(track) = track else {
        return;
    };
    for (col, cr) in cols {
        let cell = Rect::new(cr.x, r.y, cr.w, r.h);
        if cell.x >= r.right() {
            break;
        }
        if *col == Col::Mark {
            if playing {
                let shape = if v.model.status == PlayStatus::Paused {
                    icons::MARK_PAUSED
                } else {
                    icons::MARK_PLAYING
                };
                cx.icon(shape, cell, c.mark);
            } else if let Some(q) = v.model.queue_position(v.playlist, i) {
                cx.c.text(
                    &q.to_string(),
                    cell,
                    &list_style(cx, c.text, c.weight)
                        .align(Align::Center)
                        .tnum(true),
                );
            }
            continue;
        }
        let text = match col {
            Col::Custom(id) => {
                buf.clear();
                if let Some(c) = v.custom.get(*id) {
                    buf.push_str(&c.text(&crate::ui::fmt::TrackFields(track)));
                }
                buf.as_str()
            }
            _ => cell_str(*col, track, buf),
        };
        if text.is_empty() {
            continue;
        }
        let color = match col {
            Col::Number | Col::Duration => c.secondary,
            _ => c.text,
        };
        // A column running past the list is cut at its edge (with an ellipsis).
        let right = (cell.right() - pad).min(r.right() - pad);
        let text_r = Rect::new(cell.x + pad, cell.y, (right - cell.x - pad).max(0), cell.h);
        if text_r.w < pad {
            continue;
        }
        let style = list_style(cx, color, c.weight)
            .align(col_align(*col, v.custom))
            .tnum(col_tnum(*col, v.custom));
        cx.c.text(text, text_r, &style);
    }
}

/// Scroll thumb rectangle inside the scrollbar, if the content overflows.
pub fn thumb_rect(
    sb: Rect,
    content_h: u64,
    view_h: i32,
    scroll: i64,
    thin: bool,
    scale: f32,
) -> Option<Rect> {
    if content_h <= view_h.max(0) as u64 || sb.h <= 0 {
        return None;
    }
    let margin = if thin { px(3, scale) } else { px(2, scale) };
    let track_h = sb.h as f64;
    let min_len = px(20, scale) as f64;
    let len = (track_h * view_h as f64 / content_h as f64)
        .max(min_len)
        .min(track_h);
    let max_scroll = (content_h - view_h.max(0) as u64) as f64;
    let frac = (scroll.max(0) as f64 / max_scroll).clamp(0.0, 1.0);
    let y = sb.y as f64 + (track_h - len) * frac;
    Some(Rect::new(
        sb.x + margin,
        y.round() as i32,
        (sb.w - 2 * margin).max(1),
        len.round() as i32,
    ))
}

pub fn draw_scrollbar(cx: &Ctx, sb: Rect, thumb: Option<Rect>, st: ScrollState) {
    let t = cx.t;
    cx.c.fill(sb, t.scroll_track);
    if let Some(th) = thumb {
        let c = match st {
            ScrollState::Normal => t.scroll_thumb,
            ScrollState::Hover => t.scroll_thumb_hover,
            ScrollState::Drag => t.scroll_thumb_drag,
        };
        cx.c.fill(th, c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_widths_a() {
        let cols = layout_columns(Rect::new(265, 78, 993, 20), &columns_a(), 1.0);
        let w: Vec<i32> = cols.iter().map(|c| c.1.w).collect();
        assert_eq!(w, vec![20, 36, 433, 200, 240, 64]);
        assert_eq!(cols.last().map(|c| c.1.right()), Some(1258));
    }

    /// Faz 50: in a narrow list Artist and Album give up width in proportion,
    /// then Title; Mark, # and Duration keep theirs and the last column ends at
    /// the list's right edge.
    #[test]
    fn narrow_lists_keep_every_column() {
        // The smallest window (800 px): the list is 520 px wide.
        let cols = layout_columns(Rect::new(265, 78, 520, 20), &columns_a(), 1.0);
        let w: Vec<i32> = cols.iter().map(|c| c.1.w).collect();
        assert_eq!(w, vec![20, 36, 120, 130, 150, 64]);
        assert_eq!(cols.last().map(|c| c.1.right()), Some(785));
        // Narrower still: the text columns stop at 60, then Title gives way.
        let cols = layout_columns(Rect::new(0, 0, 300, 20), &columns_a(), 1.0);
        let w: Vec<i32> = cols.iter().map(|c| c.1.w).collect();
        assert_eq!(w, vec![20, 36, 60, 60, 60, 64]);
        // At 150 % the same proportions, in pixels.
        let cols = layout_columns(Rect::new(0, 0, 780, 30), &columns_a(), 1.5);
        assert_eq!(cols.last().map(|c| c.1.right()), Some(780));
        assert_eq!(cols[5].1.w, 96);
        // Wide enough: unchanged, Title takes the rest.
        let cols = layout_columns(Rect::new(0, 0, 700, 20), &columns_a(), 1.0);
        let w: Vec<i32> = cols.iter().map(|c| c.1.w).collect();
        assert_eq!(w, vec![20, 36, 140, 200, 240, 64]);
    }

    #[test]
    fn stars_and_dates() {
        assert_eq!(rating_stars(3), "\u{2605}\u{2605}\u{2605}\u{2606}\u{2606}");
        assert_eq!(rating_stars(0), "");
        assert_eq!(rating_stars(9), "\u{2605}".repeat(5));
        assert_eq!(format_unix_date(0), "");
        assert_eq!(format_unix_date(1_700_000_000), "2023-11-14 22:13");
        for ms in [
            0,
            999,
            1000,
            59_999,
            60_000,
            3_599_999,
            3_600_000,
            36_000_000_000,
        ] {
            let mut s = String::new();
            push_duration(&mut s, ms);
            assert_eq!(s, crate::library::track::format_duration(ms), "{ms}");
        }
    }

    #[test]
    fn cells_borrow_or_reuse_one_buffer() {
        let t = TrackInfo {
            path: "C:\\Music\\A\\03 Song.flac".into(),
            artist: "Artist".into(),
            track_no: 3,
            duration_ms: 185_000,
            rating: 4,
            play_count: 12,
            last_played: 1_700_000_000,
            ..Default::default()
        };
        let expected = [
            (Col::Mark, ""),
            (Col::Number, "3"),
            (Col::Title, "03 Song"),
            (Col::Artist, "Artist"),
            (Col::Album, ""),
            (Col::Duration, "3:05"),
            (Col::AlbumArtist, "Artist"),
            (Col::Disc, ""),
            (Col::Rating, "\u{2605}\u{2605}\u{2605}\u{2605}\u{2606}"),
            (Col::PlayCount, "12"),
            (Col::LastPlayed, "2023-11-14 22:13"),
            (Col::FileName, "03 Song.flac"),
            (Col::Path, "C:\\Music\\A\\03 Song.flac"),
        ];
        let mut buf = String::new();
        for (col, text) in expected {
            assert_eq!(cell_str(col, &t, &mut buf), text, "{col:?}");
            assert_eq!(cell_text(col, &t), text, "{col:?}");
        }
        let stream = TrackInfo {
            path: "https://radio.example/live".into(),
            ..Default::default()
        };
        assert_eq!(cell_str(Col::Duration, &stream, &mut buf), "\u{2014}");
        assert_eq!(cell_str(Col::Title, &stream, &mut buf), stream.path);
    }

    #[test]
    fn column_titles_come_from_the_language_files() {
        use crate::i18n::{text_in, Lang};
        assert_eq!(Col::Number.label(), "#");
        assert_eq!(Col::Title.label(), "Title");
        assert_eq!(Col::SampleRate.label(), "Sample rate");
        assert_eq!(text_in(Lang::Tr, "list.col_title"), "Başlık");
        assert_eq!(text_in(Lang::Tr, "list.col_duration"), "Süre");
    }

    #[test]
    fn thumb() {
        let sb = Rect::new(0, 0, 17, 100);
        assert_eq!(thumb_rect(sb, 50, 100, 0, false, 1.0), None);
        let th = thumb_rect(sb, 400, 100, 300, false, 1.0);
        assert_eq!(th.map(|r| r.bottom()), Some(100));
        assert_eq!(th.map(|r| r.x), Some(2));
    }
}

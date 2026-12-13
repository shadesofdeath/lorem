//! Playlist view: column header, grouped rows, focus, scrollbar (§7.4–§7.6).

use crate::app::model::{Model, PlayStatus};
use crate::geom::{px, Color, Rect};
use crate::library::track::{format_duration, TrackInfo};
use crate::playlist::groups::{RowAt, Span};
use crate::sys::d2d::{Align, PixelImage};
use crate::ui::draw::{Ctx, W_REGULAR, W_SEMIBOLD};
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
}

impl Col {
    /// Optional columns offered in the header context menu (§15 "Sütunlar").
    pub const OPTIONAL: [Col; 12] = [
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
    ];

    pub fn label(self) -> &'static str {
        match self {
            Col::Mark => "",
            Col::Number => "#",
            Col::Title => "Title",
            Col::Artist => "Artist",
            Col::Album => "Album",
            Col::Duration => "Duration",
            Col::AlbumArtist => "Album artist",
            Col::Date => "Date",
            Col::Genre => "Genre",
            Col::Disc => "Disc",
            Col::Codec => "Codec",
            Col::Bitrate => "Bitrate",
            Col::SampleRate => "Sample rate",
            Col::Rating => "Rating",
            Col::PlayCount => "Play count",
            Col::LastPlayed => "Last played",
            Col::FileName => "File name",
            Col::Path => "Path",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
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
        }
    }

    pub fn from_key(k: &str) -> Option<Col> {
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

    pub fn align(self) -> Align {
        match self {
            Col::Number | Col::Duration | Col::Bitrate | Col::SampleRate | Col::PlayCount => {
                Align::Right
            }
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
            Col::SampleRate => 80,
            Col::Date => 64,
            Col::LastPlayed => 120,
            Col::Path => 300,
            _ => 150,
        }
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

/// Column x-ranges inside `header` (Title takes the remaining width, min 120).
pub fn layout_columns(header: Rect, cols: &[ColumnSpec], scale: f32) -> Vec<(Col, Rect)> {
    let fixed: i32 = cols
        .iter()
        .filter(|c| c.col != Col::Title)
        .map(|c| px(c.width, scale))
        .sum();
    let mut x = header.x;
    cols.iter()
        .map(|c| {
            let w = if c.col == Col::Title {
                (header.w - fixed).max(px(c.width.max(120), scale))
            } else {
                px(c.width, scale)
            };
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
        // Right-aligned labels may use the left padding (B: "Duration" in 56 px).
        let lead = if col.align() == Align::Right {
            cx.px(2)
        } else {
            pad
        };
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
        let style = cx.style(color).align(col.align());
        cx.c.text(col.label(), text_r, &style);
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
            t.accent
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
        return RowColors {
            bg: Some(t.selection_inactive),
            text,
            secondary: if playing { text } else { secondary_normal },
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
    let num = |n: u32| if n == 0 { String::new() } else { n.to_string() };
    match col {
        Col::Mark => String::new(),
        Col::Number => num(t.track_no),
        Col::Title => t.display_title(),
        Col::Artist => t.artist.clone(),
        Col::Album => t.album.clone(),
        Col::Duration => {
            if t.is_stream() || t.duration_ms == 0 {
                "\u{2014}".to_string()
            } else {
                format_duration(t.duration_ms)
            }
        }
        Col::AlbumArtist => t.album_artist_or_artist().to_string(),
        Col::Date => t.date.clone(),
        Col::Genre => t.genre.clone(),
        Col::Disc => num(t.disc_no),
        Col::Codec => t.codec.clone(),
        Col::Bitrate => num(t.bitrate),
        Col::SampleRate => num(t.samplerate),
        Col::Rating => rating_stars(t.rating),
        Col::PlayCount => {
            if t.play_count == 0 {
                String::new()
            } else {
                t.play_count.to_string()
            }
        }
        Col::LastPlayed => format_unix_date(t.last_played),
        Col::FileName => t.file_name().to_string(),
        Col::Path => t.path.clone(),
    }
}

/// `★★★☆☆` (U+2605 / U+2606); empty when unrated.
pub fn rating_stars(r: u8) -> String {
    if r == 0 {
        return String::new();
    }
    let r = r.min(5) as usize;
    let mut s = "\u{2605}".repeat(r);
    s.push_str(&"\u{2606}".repeat(5 - r));
    s
}

/// `YYYY-MM-DD HH:MM` (UTC) or empty.
pub fn format_unix_date(ts: i64) -> String {
    if ts <= 0 {
        return String::new();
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
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        secs / 3600,
        (secs / 60) % 60
    )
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
                draw_item(cx, r, v, i, &header_cols, pad);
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
    let block = 2 * line + gap;
    let top = rows.y + (rows.h - cx.px(60) - block) / 2;
    let r1 = Rect::new(rows.x, top, rows.w, line);
    let r2 = Rect::new(rows.x, top + line + gap, rows.w, line);
    cx.c.text(
        "This playlist is empty",
        r1,
        &cx.style_w(t.text, W_SEMIBOLD).align(Align::Center),
    );
    cx.c.text(
        "Drag files here, or use File \u{203A} Add files\u{2026} (Ctrl+O)",
        r2,
        &cx.style(t.text_secondary).align(Align::Center),
    );
}

fn draw_group_a(cx: &Ctx, r: Rect, title: Option<&String>) {
    let t = cx.t;
    let top = cx.px(3);
    let text_r = Rect::new(r.x + cx.px(6), r.y + top, r.w - cx.px(6), r.h - top);
    let text = title.map(|s| s.as_str()).unwrap_or("");
    let style = cx.style_w(t.text, W_SEMIBOLD);
    cx.c.text(text, text_r, &style);
    let tw = cx.measure(text, W_SEMIBOLD);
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
    let line = cx.px(16);
    let l1 = Rect::new(tx, cy, tw, line);
    let l2 = Rect::new(tx, cy + line, tw, line);
    cx.c.text(
        title.map(|s| s.as_str()).unwrap_or(""),
        l1,
        &cx.style_w(t.text, W_SEMIBOLD),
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
        let n = span.len;
        let mut parts: Vec<String> = Vec::new();
        if !first.genre.is_empty() {
            parts.push(first.genre.clone());
        }
        if !first.codec.is_empty() {
            parts.push(first.codec.clone());
        }
        parts.push(format!("{n} {}", if n == 1 { "track" } else { "tracks" }));
        parts.push(format_duration(total));
        cx.c.text(
            &parts.join(" \u{00B7} "),
            l2,
            &cx.style(t.text_secondary).tnum(true),
        );
    }
}

fn draw_item(cx: &Ctx, r: Rect, v: &ListView, i: usize, cols: &[(Col, Rect)], pad: i32) {
    let t = cx.t;
    let Some(p) = v.model.playlists.get(v.playlist) else {
        return;
    };
    let Some(track) = p.items.get(i).and_then(|id| v.model.track(*id)) else {
        return;
    };
    let selected = p.is_selected(i);
    let playing = v.model.is_playing_item(v.playlist, i);
    let hover = v.hover_row == Some(i);
    let c = row_colors(cx, v, selected, playing, hover);
    if let Some(bg) = c.bg {
        cx.c.fill(r, bg);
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
                    &cx.style_w(c.text, c.weight).align(Align::Center).tnum(true),
                );
            }
            continue;
        }
        let text = cell_text(*col, track);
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
        let style = cx
            .style_w(color, c.weight)
            .align(col.align())
            .tnum(col.tnum());
        cx.c.text(&text, text_r, &style);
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

    #[test]
    fn stars_and_dates() {
        assert_eq!(rating_stars(3), "\u{2605}\u{2605}\u{2605}\u{2606}\u{2606}");
        assert_eq!(rating_stars(0), "");
        assert_eq!(format_unix_date(0), "");
        assert_eq!(format_unix_date(1_700_000_000), "2023-11-14 22:13");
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

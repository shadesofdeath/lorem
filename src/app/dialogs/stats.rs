//! Listening statistics (Faz 29, Library › Listening statistics…). At the top
//! the period (last 7 or 30 days, this or last year, all time) and what the
//! lists and charts measure (listens or listening time); then the period's
//! totals in seven tiles; on the left the top artists, albums, tracks and
//! genres and the most skipped tracks, on the right listens over time (per day
//! or per month), by hour and by weekday; at the bottom two lists to rediscover
//! music: forgotten favourites and tracks added but never played. The report is
//! built on a worker thread ([`statistics::Worker`]); the window only draws it,
//! statically (no animation). Tracks play from here in the "Library Selection"
//! playlist; an artist's, album's or genre's tracks, or a whole list, go to a
//! new playlist.

use super::{Action, Buttons, DialogWin, Env};
use crate::app::statistics::{self, Answer, Choice, Group, Job, Report, Request, Worker};
use crate::geom::{px, Color, Rect};
use crate::library::stats::{weekday, By, Clock, Date, Period, Ranked, Summary, Totals};
use crate::library::track::TrackInfo;
use crate::sys::d2d::{Align, BitmapTarget, Canvas, Gfx};
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::ui::draw::{font, Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::fmt::format_count;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, ButtonLook, BUTTON_H};
use crate::ui::widgets::linelist::{LineList, Press, ROW_H};
use crate::util::text::format_duration;
use crate::{t, tn};
use std::path::PathBuf;

const PAD: i32 = 12;
/// Client size at 96 DPI, and the smallest.
const SIZE: (i32, i32) = (980, 700);
const MIN: (i32, i32) = (820, 600);
/// Between the window's sections.
const GAP: i32 = 12;
const SEG_GAP: i32 = 4;
/// Text padding of the period and measure buttons, and their least width.
const SEG_PAD: i32 = 12;
const SEG_MIN_W: i32 = 64;
/// Text padding of the top list buttons (less when the column is narrow).
const TAB_PAD: i32 = 10;
const TAB_PAD_MIN: i32 = 4;
const TILE_H: i32 = 48;
const TILE_GAP: i32 = 8;
const TILE_PAD: i32 = 10;
/// The left column's share of the width (top lists, forgotten favourites).
const LEFT_SHARE: f32 = 0.46;
/// Rows the rediscover lists show.
const REDISCOVER_ROWS: i32 = 6;
/// Top list columns: rank, the two numbers, the gaps and the row padding.
const RANK_W: i32 = 26;
const NUM_W: i32 = 64;
const COL_GAP: i32 = 8;
const CELL_PAD: i32 = 6;
/// Chart panels: side padding, the row above the bars (largest value, hovered
/// bar), the labels under them.
const CHART_PAD: i32 = 8;
const CHART_TOP: i32 = 24;
const AXIS_H: i32 = 18;
const LINE_H: i32 = 18;
/// The worker's answers: `WM_APP` offset of this window's own messages.
const APP_STATS: u32 = 1;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_LEFT: u32 = 0x25;
const VK_RIGHT: u32 = 0x27;
const VK_F5: u32 = 0x74;
const DASH: &str = "\u{2013}";

/// The top list shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TopKind {
    #[default]
    Artists,
    Albums,
    Tracks,
    Genres,
    Skipped,
}

impl TopKind {
    pub const ALL: [TopKind; 5] = [
        TopKind::Artists,
        TopKind::Albums,
        TopKind::Tracks,
        TopKind::Genres,
        TopKind::Skipped,
    ];

    /// Rows are tracks (they play; the others go to a playlist).
    pub fn tracks(self) -> bool {
        matches!(self, TopKind::Tracks | TopKind::Skipped)
    }
}

/// The charts, left to right and top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chart {
    Timeline,
    Hours,
    Weekdays,
}

impl Chart {
    pub const ALL: [Chart; 3] = [Chart::Timeline, Chart::Hours, Chart::Weekdays];
}

// -- Texts ----------------------------------------------------------------------------

pub fn period_label(c: Choice) -> &'static str {
    match c {
        Choice::Week => t!("dialog.stats.week"),
        Choice::Month => t!("dialog.stats.month"),
        Choice::ThisYear => t!("dialog.stats.this_year"),
        Choice::LastYear => t!("dialog.stats.last_year"),
        Choice::AllTime => t!("dialog.stats.all_time"),
    }
}

fn by_label(b: By) -> &'static str {
    match b {
        By::Listens => t!("dialog.stats.by_listens"),
        By::Time => t!("dialog.stats.by_time"),
    }
}

fn tab_label(k: TopKind) -> &'static str {
    match k {
        TopKind::Artists => t!("dialog.stats.artists"),
        TopKind::Albums => t!("dialog.stats.albums"),
        TopKind::Tracks => t!("dialog.stats.tracks"),
        TopKind::Genres => t!("dialog.stats.genres"),
        TopKind::Skipped => t!("dialog.stats.skipped"),
    }
}

/// Play, Send to playlist, Close.
fn button_labels() -> [&'static str; 3] {
    [
        t!("dialog.stats.play"),
        t!("dialog.stats.send"),
        t!("dialog.stats.close"),
    ]
}

/// Monday = 0.
fn weekday_short(i: usize) -> &'static str {
    match i {
        0 => t!("dialog.stats.mon"),
        1 => t!("dialog.stats.tue"),
        2 => t!("dialog.stats.wed"),
        3 => t!("dialog.stats.thu"),
        4 => t!("dialog.stats.fri"),
        5 => t!("dialog.stats.sat"),
        _ => t!("dialog.stats.sun"),
    }
}

fn month_short(m: u8) -> &'static str {
    match m {
        1 => t!("dialog.stats.jan"),
        2 => t!("dialog.stats.feb"),
        3 => t!("dialog.stats.mar"),
        4 => t!("dialog.stats.apr"),
        5 => t!("dialog.stats.may"),
        6 => t!("dialog.stats.jun"),
        7 => t!("dialog.stats.jul"),
        8 => t!("dialog.stats.aug"),
        9 => t!("dialog.stats.sep"),
        10 => t!("dialog.stats.oct"),
        11 => t!("dialog.stats.nov"),
        _ => t!("dialog.stats.dec"),
    }
}

/// `Dec 8` / `8 Ara`.
fn day_month(d: Date) -> String {
    t!(
        "dialog.stats.day_month",
        day = d.day,
        month = month_short(d.month)
    )
}

/// `Dec 2026` / `Ara 2026`.
fn month_year(d: Date) -> String {
    t!(
        "dialog.stats.month_year",
        month = month_short(d.month),
        year = d.year
    )
}

/// `2026-12-14`, as the playlist shows dates.
fn iso(d: Date) -> String {
    format!("{:04}-{:02}-{:02}", d.year, d.month, d.day)
}

fn iso_date(clock: Clock, unix: i64) -> String {
    if unix <= 0 {
        String::new()
    } else {
        iso(statistics::local_date(clock, unix))
    }
}

/// The period's days for the status line: `2026-11-15 – 2026-12-14`.
pub fn range_text(r: &Report) -> String {
    match r.days() {
        Some((a, b)) if a == b => iso(a),
        Some((a, b)) => format!("{} \u{2013} {}", iso(a), iso(b)),
        None => String::new(),
    }
}

/// The seven tiles: label and value (dashes while the first report is read).
pub fn tile_texts(s: Option<&Summary>) -> [(&'static str, String); 7] {
    let count = |f: fn(&Summary) -> u64| s.map_or_else(|| DASH.to_string(), |s| format_count(f(s)));
    [
        (
            t!("dialog.stats.tile_time"),
            s.map_or_else(
                || DASH.to_string(),
                |s| format_duration(s.totals.listened_ms),
            ),
        ),
        (t!("dialog.stats.tile_listens"), count(|s| s.totals.listens)),
        (t!("dialog.stats.tile_tracks"), count(|s| s.tracks)),
        (t!("dialog.stats.tile_artists"), count(|s| s.artists)),
        (t!("dialog.stats.tile_albums"), count(|s| s.albums)),
        (t!("dialog.stats.tile_days"), count(|s| s.active_days)),
        (t!("dialog.stats.tile_skips"), count(|s| s.totals.skips)),
    ]
}

fn metric(t: &Totals, by: By) -> u64 {
    match by {
        By::Listens => t.listens,
        By::Time => t.listened_ms,
    }
}

/// `12 listens`, or a listening time (`3:20:41`).
pub fn measure_text(t: &Totals, by: By) -> String {
    match by {
        By::Listens => tn!(
            "dialog.stats.listens",
            t.listens,
            count = format_count(t.listens)
        ),
        By::Time => format_duration(t.listened_ms),
    }
}

/// A chart's largest value: `25`, `3:12:00`.
fn axis_text(v: u64, by: By) -> String {
    match by {
        By::Listens => format_count(v),
        By::Time => format_duration(v),
    }
}

/// What the window shows instead of the lists and charts: nothing ever recorded,
/// or nothing in the period; `None` when there is something to show.
pub fn empty_texts(r: &Report) -> Option<(&'static str, &'static str)> {
    if r.history == 0 {
        Some((
            t!("dialog.stats.empty_title"),
            t!("dialog.stats.empty_body"),
        ))
    } else if r.is_empty() {
        Some((
            t!("dialog.stats.period_empty_title"),
            t!("dialog.stats.period_empty_body"),
        ))
    } else {
        None
    }
}

/// One row of a top list as shown: rank, name, a second name in the secondary
/// colour (an album's or a track's artist) and the two number columns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TopRow {
    pub rank: String,
    pub name: String,
    pub sub: String,
    pub first: String,
    pub second: String,
}

/// Listens and time; for the most skipped tracks skips and listens.
pub fn top_rows(kind: TopKind, list: &[Ranked]) -> Vec<TopRow> {
    list.iter()
        .enumerate()
        .map(|(i, r)| {
            let (first, second) = match kind {
                TopKind::Skipped => (format_count(r.totals.skips), format_count(r.totals.listens)),
                _ => (
                    format_count(r.totals.listens),
                    format_duration(r.totals.listened_ms),
                ),
            };
            let sub = match kind {
                TopKind::Albums | TopKind::Tracks | TopKind::Skipped => r.artist.clone(),
                TopKind::Artists | TopKind::Genres => String::new(),
            };
            TopRow {
                rank: (i + 1).to_string(),
                name: r.name.clone(),
                sub,
                first,
                second,
            }
        })
        .collect()
}

/// Column titles of a top list: name, first number, second number.
fn top_headers(kind: TopKind) -> (&'static str, &'static str, &'static str) {
    let (listens, time) = (t!("dialog.stats.col_listens"), t!("dialog.stats.col_time"));
    match kind {
        TopKind::Artists => (t!("dialog.stats.col_artist"), listens, time),
        TopKind::Albums => (t!("dialog.stats.col_album"), listens, time),
        TopKind::Tracks => (t!("dialog.stats.col_track"), listens, time),
        TopKind::Genres => (t!("dialog.stats.col_genre"), listens, time),
        TopKind::Skipped => (
            t!("dialog.stats.col_track"),
            t!("dialog.stats.col_skips"),
            listens,
        ),
    }
}

/// The number column the list is ranked by (0: first, 1: second).
fn lead_column(kind: TopKind, by: By) -> usize {
    match (kind, by) {
        (TopKind::Skipped, _) | (_, By::Listens) => 0,
        (_, By::Time) => 1,
    }
}

/// An empty top list in a period with listens.
fn top_empty(kind: TopKind) -> &'static str {
    match kind {
        TopKind::Skipped => t!("dialog.stats.no_skips"),
        TopKind::Genres => t!("dialog.stats.no_genres"),
        _ => t!("dialog.stats.nothing"),
    }
}

fn ranked(r: &Report, kind: TopKind) -> &[Ranked] {
    match kind {
        TopKind::Artists => &r.artists,
        TopKind::Albums => &r.albums,
        TopKind::Tracks => &r.tracks,
        TopKind::Genres => &r.genres,
        TopKind::Skipped => &r.skipped,
    }
}

/// `Artist – Album` (the album alone when its artist is unknown).
fn album_name(r: &Ranked) -> String {
    if r.artist.trim().is_empty() {
        r.name.clone()
    } else {
        format!("{} \u{2013} {}", r.artist, r.name)
    }
}

fn chart_title(chart: Chart, daily: bool, by: By) -> &'static str {
    match (chart, daily, by) {
        (Chart::Timeline, true, By::Listens) => t!("dialog.stats.per_day"),
        (Chart::Timeline, true, By::Time) => t!("dialog.stats.per_day_time"),
        (Chart::Timeline, false, By::Listens) => t!("dialog.stats.per_month"),
        (Chart::Timeline, false, By::Time) => t!("dialog.stats.per_month_time"),
        (Chart::Hours, ..) => t!("dialog.stats.by_hour"),
        (Chart::Weekdays, ..) => t!("dialog.stats.by_weekday"),
    }
}

fn chart_len(r: &Report, chart: Chart) -> usize {
    match chart {
        Chart::Timeline => r.timeline.len(),
        Chart::Hours => r.hours.len(),
        Chart::Weekdays => r.weekdays.len(),
    }
}

fn chart_totals(r: &Report, chart: Chart, i: usize) -> Option<Totals> {
    match chart {
        Chart::Timeline => r.timeline.get(i).map(|b| b.totals),
        Chart::Hours => r.hours.get(i).copied(),
        Chart::Weekdays => r.weekdays.get(i).copied(),
    }
}

/// The bars' values in the chosen measure.
pub fn chart_values(r: &Report, chart: Chart, by: By) -> Vec<u64> {
    (0..chart_len(r, chart))
        .filter_map(|i| chart_totals(r, chart, i))
        .map(|t| metric(&t, by))
        .collect()
}

/// The labels under a chart's bars: (bar, text, major). When there is no room
/// for all, majors are kept first.
pub fn axis_labels(r: &Report, chart: Chart) -> Vec<(usize, String, bool)> {
    match chart {
        Chart::Hours => (0..24)
            .step_by(3)
            .map(|h| (h, h.to_string(), h % 6 == 0))
            .collect(),
        Chart::Weekdays => (0..7)
            .map(|d| (d, weekday_short(d).to_string(), true))
            .collect(),
        Chart::Timeline => {
            let n = r.timeline.len();
            let days = r.timeline.iter().enumerate();
            if r.choice.daily() && n <= 7 {
                days.map(|(i, b)| (i, weekday_short(weekday(b.date.day_number())).into(), true))
                    .collect()
            } else if r.choice.daily() {
                // Every seventh day back from today.
                days.filter(|(i, _)| (n - 1 - i).is_multiple_of(7))
                    .map(|(i, b)| (i, day_month(b.date), true))
                    .collect()
            } else if matches!(r.period, Period::Year(_)) {
                days.map(|(i, b)| (i, month_short(b.date.month).into(), true))
                    .collect()
            } else {
                // All time: each year at its January (and at the first bar),
                // the months between when there is room.
                days.map(|(i, b)| {
                    if b.date.month == 1 || i == 0 {
                        (i, b.date.year.to_string(), true)
                    } else {
                        (i, month_short(b.date.month).into(), false)
                    }
                })
                .collect()
            }
        }
    }
}

/// What a hovered bar shows: `Tue Dec 8 · 12 listens`, `18:00–19:00 · 1:02:03`.
pub fn hover_text(r: &Report, chart: Chart, i: usize, by: By) -> String {
    let Some(totals) = chart_totals(r, chart, i) else {
        return String::new();
    };
    let label = match chart {
        Chart::Timeline => match r.timeline.get(i) {
            Some(b) if r.choice.daily() => format!(
                "{} {}",
                weekday_short(weekday(b.date.day_number())),
                day_month(b.date)
            ),
            Some(b) => month_year(b.date),
            None => String::new(),
        },
        Chart::Hours => format!("{:02}:00\u{2013}{:02}:00", i, (i + 1) % 24),
        Chart::Weekdays => weekday_short(i).to_string(),
    };
    format!("{label} \u{00B7} {}", measure_text(&totals, by))
}

// -- Geometry ---------------------------------------------------------------------

/// Bar heights in a plot `h` pixels high, proportional to the largest value; a
/// value above zero is at least 2 px tall.
pub fn bar_heights(values: &[u64], h: i32) -> Vec<i32> {
    let max = values.iter().copied().max().unwrap_or(0);
    values
        .iter()
        .map(|&v| {
            if v == 0 || max == 0 || h <= 0 {
                0
            } else {
                let scaled = (v as f64 / max as f64 * f64::from(h)).round() as i32;
                scaled.clamp(2.min(h), h)
            }
        })
        .collect()
}

/// Bar `i`'s column of `n` across `plot`.
fn slot_rect(plot: Rect, n: usize, i: usize) -> Rect {
    let n = n.max(1) as i64;
    let x0 = plot.x + (i64::from(plot.w) * i as i64 / n) as i32;
    let x1 = plot.x + (i64::from(plot.w) * (i as i64 + 1) / n) as i32;
    Rect::new(x0, plot.y, x1 - x0, plot.h)
}

/// The bars: centred in their columns, 70 % as wide, `heights` tall from the
/// plot's bottom.
fn bar_rects(plot: Rect, heights: &[i32]) -> Vec<Rect> {
    let n = heights.len();
    heights
        .iter()
        .enumerate()
        .map(|(i, &h)| {
            let slot = slot_rect(plot, n, i);
            let w = ((slot.w as f32 * 0.7).round() as i32).clamp(1.min(slot.w), slot.w);
            Rect::new(slot.x + (slot.w - w) / 2, plot.bottom() - h, w, h)
        })
        .collect()
}

/// The bars' area inside a chart panel.
fn plot_rect(panel: Rect, s: f32) -> Rect {
    let side = px(CHART_PAD, s);
    let top = px(CHART_TOP, s);
    let below = px(AXIS_H, s) + px(4, s);
    Rect::new(
        panel.x + side,
        panel.y + top,
        (panel.w - 2 * side).max(0),
        (panel.h - top - below).max(0),
    )
}

/// The labels that fit under the bars at least `margin` apart, majors first:
/// (where the text is, measured; the text).
fn fitted_labels(
    labels: &[(usize, String, bool)],
    plot: Rect,
    n: usize,
    measure: &dyn Fn(&str) -> i32,
    margin: i32,
) -> Vec<(Rect, String)> {
    let mut kept: Vec<(Rect, String)> = Vec::new();
    for major in [true, false] {
        for (i, text, m) in labels {
            if *m != major {
                continue;
            }
            let w = measure(text);
            let slot = slot_rect(plot, n, *i);
            let x = (slot.x + slot.w / 2 - w / 2).clamp(plot.x, (plot.right() - w).max(plot.x));
            let r = Rect::new(x, plot.bottom(), w, 1);
            let free = kept
                .iter()
                .all(|(k, _)| r.x >= k.right() + margin || r.right() + margin <= k.x);
            if free {
                kept.push((r, text.clone()));
            }
        }
    }
    kept
}

/// Top list columns of a row (or of the column titles).
struct Cols {
    rank: Rect,
    name: Rect,
    first: Rect,
    second: Rect,
}

fn columns(row: Rect, s: f32) -> Cols {
    let (pad, gap) = (px(CELL_PAD, s), px(COL_GAP, s));
    let num_w = px(NUM_W, s);
    let second = Rect::new(row.right() - pad - num_w, row.y, num_w, row.h);
    let first = Rect::new(second.x - gap - num_w, row.y, num_w, row.h);
    let rank = Rect::new(row.x + pad, row.y, px(RANK_W, s), row.h);
    let name_x = rank.right() + gap;
    let name = Rect::new(name_x, row.y, (first.x - gap - name_x).max(0), row.h);
    Cols {
        rank,
        name,
        first,
        second,
    }
}

fn text_w(gfx: &Gfx, text: &str, s: f32) -> i32 {
    gfx.measure(text, font(s, W_REGULAR)).ceil() as i32
}

/// A row of option buttons from `x`: each as wide as its text with `pad` on
/// both sides, at least `min_w`.
fn segments(gfx: &Gfx, labels: &[&str], x: i32, y: i32, s: f32, pad: i32, min_w: i32) -> Vec<Rect> {
    let (gap, h) = (px(SEG_GAP, s), px(BUTTON_H, s));
    let mut x = x;
    labels
        .iter()
        .map(|label| {
            let w = (text_w(gfx, label, s) + 2 * pad).max(min_w);
            let r = Rect::new(x, y, w, h);
            x += w + gap;
            r
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
struct Layout {
    period: Vec<Rect>,
    by_label: Rect,
    by: Vec<Rect>,
    tiles: Vec<Rect>,
    /// Lists and charts, or the message that there is nothing to show.
    main: Rect,
    tabs: Vec<Rect>,
    /// The top list's column titles (the list is under them).
    head: Rect,
    top: Rect,
    /// Per chart: its title and its panel.
    titles: [Rect; 3],
    panels: [Rect; 3],
    /// Forgotten favourites, recently added: title, Create playlist, list.
    redis_titles: [Rect; 2],
    create: [Rect; 2],
    lists: [Rect; 2],
    status: Rect,
}

/// Places everything in a `w`×`h` client area (and the buttons in `buttons`).
fn compute_layout(gfx: &Gfx, (w, h): (i32, i32), s: f32, buttons: &mut Buttons) -> Layout {
    let pad = px(PAD, s);
    let gap = px(GAP, s);
    let bh = px(BUTTON_H, s);
    let inner_w = (w - 2 * pad).max(0);
    let mut l = Layout::default();
    // Period on the left, measure on the right.
    let periods = Choice::ALL.map(period_label);
    l.period = segments(gfx, &periods, pad, pad, s, px(SEG_PAD, s), px(SEG_MIN_W, s));
    let measures = [by_label(By::Listens), by_label(By::Time)];
    let widths: Vec<i32> = measures
        .iter()
        .map(|m| (text_w(gfx, m, s) + 2 * px(SEG_PAD, s)).max(px(SEG_MIN_W, s)))
        .collect();
    let by_w = widths.iter().sum::<i32>() + px(SEG_GAP, s);
    let by_x = w - pad - by_w;
    l.by = segments(
        gfx,
        &measures,
        by_x,
        pad,
        s,
        px(SEG_PAD, s),
        px(SEG_MIN_W, s),
    );
    let label_w = text_w(gfx, t!("dialog.stats.by"), s);
    l.by_label = Rect::new(by_x - px(8, s) - label_w, pad, label_w, bh);
    // Tiles.
    let ty = pad + bh + px(10, s);
    let (tile_gap, tile_h) = (px(TILE_GAP, s), px(TILE_H, s));
    let tile_w = (inner_w - 6 * tile_gap) / 7;
    l.tiles = (0..7)
        .map(|i| {
            let x = pad + i * (tile_w + tile_gap);
            let tw = if i == 6 { w - pad - x } else { tile_w };
            Rect::new(x, ty, tw.max(0), tile_h)
        })
        .collect();
    // Buttons and the status line beside them.
    let buttons_y = h - pad - bh;
    buttons.layout(gfx, Rect::new(pad, buttons_y, inner_w, bh), s);
    let first_button = buttons.rects.first().map_or(w - pad, |r| r.x);
    l.status = Rect::new(pad, buttons_y, (first_button - px(12, s) - pad).max(0), bh);
    // Two columns.
    let left_w = ((inner_w - gap).max(0) as f32 * LEFT_SHARE) as i32;
    let right_x = pad + left_w + gap;
    let right_w = (w - pad - right_x).max(0);
    // Rediscover lists above the buttons.
    let list_h = px(ROW_H, s) * REDISCOVER_ROWS + 2;
    let list_y = buttons_y - px(10, s) - list_h;
    let head_y = list_y - px(4, s) - bh;
    let create_w = controls::button_width(gfx, t!("dialog.stats.create"), s);
    for (k, (x, cw)) in [(pad, left_w), (right_x, right_w)].into_iter().enumerate() {
        l.create[k] = Rect::new(x + cw - create_w, head_y, create_w, bh);
        l.redis_titles[k] = Rect::new(x, head_y, (cw - create_w - px(8, s)).max(0), bh);
        l.lists[k] = Rect::new(x, list_y, cw, list_h);
    }
    // Lists and charts between the tiles and the rediscover lists.
    let main_y = ty + tile_h + gap;
    let main_bottom = (head_y - gap).max(main_y);
    l.main = Rect::new(pad, main_y, inner_w, main_bottom - main_y);
    let tabs = TopKind::ALL.map(tab_label);
    let text_sum: i32 = tabs.iter().map(|t| text_w(gfx, t, s)).sum();
    let gaps = px(SEG_GAP, s) * (tabs.len() as i32 - 1);
    let fit = (left_w - text_sum - gaps) / (2 * tabs.len() as i32);
    let tab_pad = fit.clamp(px(TAB_PAD_MIN, s), px(TAB_PAD, s));
    l.tabs = segments(gfx, &tabs, pad, main_y, s, tab_pad, 0);
    l.head = Rect::new(pad, main_y + bh + px(6, s), left_w, px(ROW_H, s));
    let top_y = l.head.bottom() - 1;
    l.top = Rect::new(pad, top_y, left_w, (main_bottom - top_y).max(0));
    let title_gap = bh + px(6, s);
    let panels_h = (main_bottom - main_y - 2 * title_gap - gap).max(0);
    let first_h = panels_h / 2;
    l.titles[0] = Rect::new(right_x, main_y, right_w, bh);
    l.panels[0] = Rect::new(right_x, main_y + title_gap, right_w, first_h);
    let y2 = l.panels[0].bottom() + gap;
    let half = ((right_w - gap) / 2).max(0);
    let week_x = right_x + half + gap;
    let second_h = (main_bottom - (y2 + title_gap)).max(0);
    l.titles[1] = Rect::new(right_x, y2, half, bh);
    l.panels[1] = Rect::new(right_x, y2 + title_gap, half, second_h);
    l.titles[2] = Rect::new(week_x, y2, (w - pad - week_x).max(0), bh);
    l.panels[2] = Rect::new(week_x, y2 + title_gap, (w - pad - week_x).max(0), second_h);
    l
}

// -- The window -------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListId {
    Top,
    Forgotten,
    Recent,
}

/// What Send to playlist sends.
#[derive(Clone, Debug, PartialEq)]
enum Sending {
    /// An artist's, album's or genre's tracks, read by the worker first.
    Group(Group, String),
    Tracks(Vec<TrackInfo>, String),
}

/// What Play plays from list `id` of `r` (top list `kind`) with row `sel`
/// selected, and where it starts: the selected track, with the rest of its list
/// after it. Top artists, albums and genres do not play.
fn playable(
    r: &Report,
    kind: TopKind,
    id: ListId,
    sel: Option<usize>,
) -> Option<(Vec<TrackInfo>, usize)> {
    let i = sel?;
    match id {
        ListId::Top => {
            if empty_texts(r).is_some() {
                return None;
            }
            let rows = match kind {
                TopKind::Tracks => &r.track_rows,
                TopKind::Skipped => &r.skipped_rows,
                _ => return None,
            };
            // A track the library no longer has is not played (nor counted).
            rows.get(i)?.as_ref()?;
            let start = rows.iter().take(i).filter(|t| t.is_some()).count();
            Some((rows.iter().flatten().cloned().collect(), start))
        }
        ListId::Forgotten => (i < r.forgotten.len()).then(|| (r.forgotten.clone(), i)),
        ListId::Recent => (i < r.recent.len()).then(|| (r.recent.clone(), i)),
    }
}

/// What Send to playlist sends from list `id`: the selected artist's, album's
/// or genre's tracks, or a list of tracks as a whole, with the new playlist's
/// name.
fn sendable(r: &Report, kind: TopKind, id: ListId, sel: Option<usize>) -> Option<Sending> {
    let period = period_label(r.choice);
    let whole = |tracks: Vec<TrackInfo>, name: String| {
        (!tracks.is_empty()).then_some(Sending::Tracks(tracks, name))
    };
    match id {
        ListId::Top if empty_texts(r).is_some() => None,
        ListId::Top => match kind {
            TopKind::Tracks => whole(
                r.track_rows.iter().flatten().cloned().collect(),
                t!("dialog.stats.playlist_top", period = period),
            ),
            TopKind::Skipped => whole(
                r.skipped_rows.iter().flatten().cloned().collect(),
                t!("dialog.stats.playlist_skipped", period = period),
            ),
            kind => {
                let row = ranked(r, kind).get(sel?)?;
                Some(match kind {
                    TopKind::Artists => {
                        Sending::Group(Group::Artist(row.name.clone()), row.name.clone())
                    }
                    TopKind::Albums => Sending::Group(
                        Group::Album {
                            artist: row.artist.clone(),
                            album: row.name.clone(),
                        },
                        album_name(row),
                    ),
                    _ => Sending::Group(Group::Genre(row.name.clone()), row.name.clone()),
                })
            }
        },
        ListId::Forgotten => whole(
            r.forgotten.clone(),
            t!("dialog.stats.playlist_forgotten").to_string(),
        ),
        ListId::Recent => whole(
            r.recent.clone(),
            t!("dialog.stats.playlist_recent", period = period),
        ),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Period,
    By,
    Tabs,
    List(ListId),
    /// Create playlist of forgotten favourites (0) or of recently added (1).
    Create(usize),
    Button(usize),
}

/// What the mouse is over (besides lists and the button row).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Period(usize),
    By(usize),
    Tab(usize),
    Create(usize),
}

pub struct StatsDialog {
    pub d: DialogWin,
    worker: Option<Worker>,
    choice: Choice,
    by: By,
    kind: TopKind,
    report: Option<Report>,
    /// The newest report asked for, and whether it is still on its way.
    seq: u64,
    loading: bool,
    error: Option<String>,
    /// A Send to playlist waiting for the worker's tracks.
    send_seq: u64,
    sending: Option<u64>,
    /// A message for the status line (until the next request).
    note: Option<String>,
    rows: Vec<TopRow>,
    top: LineList,
    forgotten: LineList,
    recent: LineList,
    focus: Focus,
    /// The list Play and Send to playlist act on.
    list: ListId,
    cues: bool,
    buttons: Buttons,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    bar_hover: Option<(Chart, usize)>,
    l: Layout,
}

impl StatsDialog {
    /// The window; `db` is the library database the worker reads (`None`: no
    /// library, so no history).
    pub fn open(owner: WindowId, env: &Env, db: Option<PathBuf>) -> Option<StatsDialog> {
        let d = DialogWin::create(owner, t!("dialog.stats.title"), SIZE, MIN, true, env.t)?;
        let worker = Worker::start(db, Some(d.win.poster()), APP_STATS);
        let mut dlg = StatsDialog {
            d,
            worker: Some(worker),
            choice: Choice::default(),
            by: By::Listens,
            kind: TopKind::default(),
            report: None,
            seq: 0,
            loading: false,
            error: None,
            send_seq: 0,
            sending: None,
            note: None,
            rows: Vec::new(),
            top: LineList::new(None),
            forgotten: LineList::new(None),
            recent: LineList::new(None),
            focus: Focus::Period,
            list: ListId::Top,
            cues: false,
            buttons: Buttons::new(&button_labels(), None),
            hover: None,
            pressed: None,
            bar_hover: None,
            l: Layout::default(),
        };
        dlg.layout(env);
        dlg.request();
        dlg.update_buttons();
        dlg.d.win.show(window::Show::Normal);
        dlg.d.win.focus();
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
        self.d.win.focus();
    }

    pub fn retheme(&mut self, env: &Env) {
        self.d.retheme(env.t);
        self.relabel(env);
    }

    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("dialog.stats.title"));
        self.buttons.labels = button_labels().to_vec();
        self.layout(env);
        self.d.win.invalidate();
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        self.l = compute_layout(env.gfx, (self.d.w, self.d.h), s, &mut self.buttons);
        self.top.set_rect(self.l.top, s);
        self.forgotten.set_rect(self.l.lists[0], s);
        self.recent.set_rect(self.l.lists[1], s);
    }

    /// Asks the worker for the report of the chosen period and measure.
    fn request(&mut self) {
        self.seq += 1;
        self.loading = true;
        self.error = None;
        self.note = None;
        if let Some(w) = &self.worker {
            w.send(Job::Report(Request {
                seq: self.seq,
                choice: self.choice,
                by: self.by,
                clock: statistics::system_clock(),
            }));
        }
        self.d.win.invalidate();
    }

    /// `APP_STATS`: reports and tracks from the worker.
    fn answers(&mut self, out: &mut Vec<Action>) {
        let Some(w) = &self.worker else {
            return;
        };
        for a in w.take() {
            match a {
                Answer::Report { seq, result } if seq == self.seq => {
                    self.loading = false;
                    match result {
                        Ok(r) => self.set_report(*r),
                        Err(e) => self.error = Some(e),
                    }
                }
                Answer::Tracks { seq, name, result } if Some(seq) == self.sending => {
                    self.sending = None;
                    match result {
                        Ok(tracks) if !tracks.is_empty() => out.push(Action::SendAs(tracks, name)),
                        Ok(_) => self.note = Some(t!("dialog.stats.no_tracks").to_string()),
                        Err(e) => self.note = Some(t!("dialog.stats.failed", error = e)),
                    }
                }
                _ => {}
            }
        }
        self.update_buttons();
        self.d.win.invalidate();
    }

    fn set_report(&mut self, r: Report) {
        self.report = Some(r);
        for l in [&mut self.top, &mut self.forgotten, &mut self.recent] {
            l.selected = None;
            l.hover = None;
            l.scroll_to(0);
        }
        self.bar_hover = None;
        self.refresh_rows();
        // A period without listens has no top list to be in.
        if !self.has_data() && matches!(self.focus, Focus::Tabs | Focus::List(ListId::Top)) {
            self.focus = Focus::Period;
        }
        if let Focus::List(id) = self.focus {
            let l = self.list_mut(id);
            if l.len > 0 {
                l.select(0);
            }
        }
    }

    fn refresh_rows(&mut self) {
        let (rows, forgotten, recent) = match &self.report {
            Some(r) => (
                top_rows(self.kind, ranked(r, self.kind)),
                r.forgotten.len(),
                r.recent.len(),
            ),
            None => (Vec::new(), 0, 0),
        };
        let shown = if self.has_data() { rows.len() } else { 0 };
        self.top.set_len(shown);
        self.rows = rows;
        self.forgotten.set_len(forgotten);
        self.recent.set_len(recent);
    }

    /// A report with something to list and chart.
    fn has_data(&self) -> bool {
        self.report
            .as_ref()
            .is_some_and(|r| empty_texts(r).is_none())
    }

    fn list_ref(&self, id: ListId) -> &LineList {
        match id {
            ListId::Top => &self.top,
            ListId::Forgotten => &self.forgotten,
            ListId::Recent => &self.recent,
        }
    }

    fn list_mut(&mut self, id: ListId) -> &mut LineList {
        match id {
            ListId::Top => &mut self.top,
            ListId::Forgotten => &mut self.forgotten,
            ListId::Recent => &mut self.recent,
        }
    }

    /// What Play plays from list `id`.
    fn play_target(&self, id: ListId) -> Option<(Vec<TrackInfo>, usize)> {
        playable(
            self.report.as_ref()?,
            self.kind,
            id,
            self.list_ref(id).selected,
        )
    }

    /// What Send to playlist sends from list `id`.
    fn send_target(&self, id: ListId) -> Option<Sending> {
        sendable(
            self.report.as_ref()?,
            self.kind,
            id,
            self.list_ref(id).selected,
        )
    }

    fn create_enabled(&self, k: usize) -> bool {
        self.report.as_ref().is_some_and(|r| {
            if k == 0 {
                !r.forgotten.is_empty()
            } else {
                !r.recent.is_empty()
            }
        })
    }

    fn update_buttons(&mut self) {
        let id = self.list;
        self.buttons.disabled = vec![
            self.play_target(id).is_none(),
            self.sending.is_some() || self.send_target(id).is_none(),
            false,
        ];
    }

    fn play(&mut self, out: &mut Vec<Action>) {
        if let Some((tracks, start)) = self.play_target(self.list) {
            out.push(Action::PlayTracks(tracks, start));
        }
    }

    fn send(&mut self, out: &mut Vec<Action>) {
        match self.send_target(self.list) {
            Some(Sending::Tracks(tracks, name)) => out.push(Action::SendAs(tracks, name)),
            Some(Sending::Group(group, name)) => {
                self.send_seq += 1;
                self.sending = Some(self.send_seq);
                self.note = None;
                if let Some(w) = &self.worker {
                    w.send(Job::Tracks {
                        seq: self.send_seq,
                        group,
                        name,
                        now: crate::sys::time::unix_now(),
                    });
                }
                self.update_buttons();
                self.d.win.invalidate();
            }
            None => {}
        }
    }

    /// Create playlist of a rediscover list.
    fn create(&mut self, k: usize, out: &mut Vec<Action>) {
        let id = if k == 0 {
            ListId::Forgotten
        } else {
            ListId::Recent
        };
        if let Some(Sending::Tracks(tracks, name)) = self.send_target(id) {
            out.push(Action::SendAs(tracks, name));
        }
    }

    /// Double click or Enter on a row: a track plays, an artist's, album's or
    /// genre's tracks go to a playlist.
    fn activate_row(&mut self, id: ListId, out: &mut Vec<Action>) {
        self.list = id;
        if id == ListId::Top && !self.kind.tracks() {
            self.send(out);
        } else {
            self.play(out);
        }
    }

    fn press(&mut self, i: usize, out: &mut Vec<Action>) {
        if self.buttons.disabled.get(i).copied().unwrap_or(false) {
            return;
        }
        match i {
            0 => self.play(out),
            1 => self.send(out),
            _ => out.push(Action::Close),
        }
    }

    fn pick_period(&mut self, i: usize) {
        if let Some(&c) = Choice::ALL.get(i) {
            if c != self.choice {
                self.choice = c;
                self.request();
            }
        }
    }

    fn pick_by(&mut self, i: usize) {
        let by = if i == 0 { By::Listens } else { By::Time };
        if by != self.by {
            self.by = by;
            self.request();
        }
    }

    fn pick_tab(&mut self, i: usize) {
        if let Some(&k) = TopKind::ALL.get(i) {
            if k != self.kind {
                self.kind = k;
                self.refresh_rows();
                self.top.selected = None;
                self.top.scroll_to(0);
                self.list = ListId::Top;
                self.update_buttons();
                self.d.win.invalidate();
            }
        }
    }

    fn order(&self) -> Vec<Focus> {
        let mut v = vec![Focus::Period, Focus::By];
        if self.has_data() {
            v.extend([Focus::Tabs, Focus::List(ListId::Top)]);
        }
        if self.create_enabled(0) {
            v.push(Focus::Create(0));
        }
        v.push(Focus::List(ListId::Forgotten));
        if self.create_enabled(1) {
            v.push(Focus::Create(1));
        }
        v.push(Focus::List(ListId::Recent));
        for i in 0..self.buttons.labels.len() {
            if !self.buttons.disabled.get(i).copied().unwrap_or(false) {
                v.push(Focus::Button(i));
            }
        }
        v
    }

    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let order = self.order();
        let n = order.len();
        let cur = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        let next = if back {
            (cur + n - 1) % n
        } else {
            (cur + 1) % n
        };
        if let Some(&f) = order.get(next) {
            self.set_focus(f);
        }
    }

    fn set_focus(&mut self, f: Focus) {
        self.focus = f;
        if let Focus::List(id) = f {
            self.list = id;
            let l = self.list_mut(id);
            if l.selected.is_none() && l.len > 0 {
                l.select(0);
            }
            self.update_buttons();
        }
        self.d.win.invalidate();
    }

    fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        if let Some(i) = self.l.period.iter().position(|r| r.contains(x, y)) {
            return Some(Hit::Period(i));
        }
        if let Some(i) = self.l.by.iter().position(|r| r.contains(x, y)) {
            return Some(Hit::By(i));
        }
        if self.has_data() {
            if let Some(i) = self.l.tabs.iter().position(|r| r.contains(x, y)) {
                return Some(Hit::Tab(i));
            }
        }
        (0..2)
            .find(|&k| self.l.create[k].contains(x, y) && self.create_enabled(k))
            .map(Hit::Create)
    }

    /// The chart bar under the mouse.
    fn bar_at(&self, x: i32, y: i32) -> Option<(Chart, usize)> {
        let r = self.report.as_ref().filter(|_| self.has_data())?;
        Chart::ALL.iter().enumerate().find_map(|(k, &chart)| {
            let panel = self.l.panels[k];
            let plot = plot_rect(panel, self.d.scale);
            let n = chart_len(r, chart);
            if !panel.contains(x, y) || n == 0 || plot.w <= 0 || x < plot.x || x >= plot.right() {
                return None;
            }
            let i = (i64::from(x - plot.x) * n as i64 / i64::from(plot.w)) as usize;
            Some((chart, i.min(n - 1)))
        })
    }

    /// The lists the mouse can use (the top list only with something in it).
    fn list_at(&self, x: i32, y: i32) -> Option<ListId> {
        [ListId::Top, ListId::Forgotten, ListId::Recent]
            .into_iter()
            .filter(|&id| id != ListId::Top || self.has_data())
            .find(|&id| self.list_ref(id).rect.contains(x, y))
    }

    fn key(&mut self, vk: u32, shift: bool, out: &mut Vec<Action>) {
        match vk {
            VK_ESCAPE => out.push(Action::Close),
            VK_TAB => self.next_focus(shift),
            VK_F5 => self.request(),
            VK_LEFT | VK_RIGHT => {
                self.cues = true;
                let right = vk == VK_RIGHT;
                let step = |i: usize, n: usize| {
                    if right {
                        (i + 1).min(n - 1)
                    } else {
                        i.saturating_sub(1)
                    }
                };
                match self.focus {
                    Focus::Period => {
                        let i = Choice::ALL.iter().position(|&c| c == self.choice);
                        self.pick_period(step(i.unwrap_or(0), Choice::ALL.len()));
                    }
                    Focus::By => self.pick_by(step(usize::from(self.by == By::Time), 2)),
                    Focus::Tabs => {
                        let i = TopKind::ALL.iter().position(|&k| k == self.kind);
                        self.pick_tab(step(i.unwrap_or(0), TopKind::ALL.len()));
                    }
                    Focus::Button(_) | Focus::Create(_) => self.next_focus(!right),
                    Focus::List(_) => {}
                }
                self.d.win.invalidate();
            }
            VK_RETURN | VK_SPACE => match self.focus {
                Focus::Button(i) => self.press(i, out),
                Focus::Create(k) => self.create(k, out),
                Focus::List(id) if vk == VK_RETURN => self.activate_row(id, out),
                _ => {}
            },
            _ => {
                if let Focus::List(id) = self.focus {
                    self.cues = true;
                    if self.list_mut(id).key(vk) {
                        self.list = id;
                        self.update_buttons();
                    }
                    self.d.win.invalidate();
                }
            }
        }
    }

    /// Handles an event of this window; `None` lets the default procedure run.
    pub fn on_event(&mut self, env: &Env, ev: Event, out: &mut Vec<Action>) -> Option<isize> {
        match ev {
            Event::Paint => {
                self.paint(env);
                Some(0)
            }
            Event::App { msg: APP_STATS, .. } => {
                self.answers(out);
                Some(0)
            }
            Event::Size {
                w, h, minimized, ..
            } => {
                if !minimized {
                    self.d.resized(w, h);
                    self.layout(env);
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::DpiChanged { dpi } => {
                self.d.scale = dpi as f32 / 96.0;
                self.retheme(env);
                None
            }
            Event::KeyDown { vk, mods, .. } => {
                self.key(vk, mods.shift, out);
                Some(0)
            }
            Event::Wheel { delta, x, y, .. } => {
                let lines = window::wheel_scroll_lines();
                let id = self.list_at(x, y).unwrap_or(ListId::Top);
                self.list_mut(id).wheel(delta, lines);
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                let mut changed = self.buttons.hover_at(x, y);
                for id in [ListId::Top, ListId::Forgotten, ListId::Recent] {
                    changed |= self.list_mut(id).mouse_move(x, y);
                }
                let hit = self.hit(x, y);
                let bar = self.bar_at(x, y);
                changed |= hit != self.hover || bar != self.bar_hover;
                self.hover = hit;
                self.bar_hover = bar;
                if changed {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.buttons.hover = None;
                self.hover = None;
                self.bar_hover = None;
                for id in [ListId::Top, ListId::Forgotten, ListId::Recent] {
                    self.list_mut(id).mouse_leave();
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseDown {
                button: MouseButton::Left,
                x,
                y,
                double,
                ..
            } => {
                if let Some(i) = self.buttons.at(x, y) {
                    self.buttons.pressed = Some(i);
                    self.buttons.hover = Some(i);
                    self.d.win.set_capture();
                    self.set_focus(Focus::Button(i));
                } else if let Some(h) = self.hit(x, y) {
                    match h {
                        Hit::Period(i) => {
                            self.set_focus(Focus::Period);
                            self.pick_period(i);
                        }
                        Hit::By(i) => {
                            self.set_focus(Focus::By);
                            self.pick_by(i);
                        }
                        Hit::Tab(i) => {
                            self.set_focus(Focus::Tabs);
                            self.pick_tab(i);
                        }
                        Hit::Create(k) => {
                            self.pressed = Some(h);
                            self.d.win.set_capture();
                            self.set_focus(Focus::Create(k));
                        }
                    }
                } else if let Some(id) = self.list_at(x, y) {
                    match self.list_mut(id).mouse_down(x, y) {
                        Press::Row(_) => {
                            self.list = id;
                            self.update_buttons();
                            if double {
                                self.focus = Focus::List(id);
                                self.activate_row(id, out);
                            }
                        }
                        Press::Thumb => self.d.win.set_capture(),
                        _ => {}
                    }
                    self.set_focus(Focus::List(id));
                }
                Some(0)
            }
            Event::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                window::WindowId::release_capture();
                for id in [ListId::Top, ListId::Forgotten, ListId::Recent] {
                    self.list_mut(id).mouse_up();
                }
                if let Some(Hit::Create(k)) = self.pressed.take() {
                    if self.hit(x, y) == Some(Hit::Create(k)) {
                        self.create(k, out);
                    }
                } else if let Some(i) = self.buttons.release(x, y) {
                    self.press(i, out);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.buttons.pressed = None;
                self.pressed = None;
                for id in [ListId::Top, ListId::Forgotten, ListId::Recent] {
                    self.list_mut(id).mouse_up();
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::SetFocus | Event::KillFocus => {
                self.d.win.invalidate();
                Some(0)
            }
            Event::Close => {
                out.push(Action::Close);
                Some(0)
            }
            _ => None,
        }
    }

    /// The line beside the buttons: a note, a failure, "Reading…" while a new
    /// report is on its way, else the period's days (before the first report
    /// the window says it in the middle).
    fn status(&self) -> String {
        if let Some(n) = &self.note {
            return n.clone();
        }
        match (&self.report, &self.error) {
            (None, _) => String::new(),
            (Some(_), Some(e)) => t!("dialog.stats.failed", error = e),
            (Some(_), None) if self.loading => t!("dialog.stats.reading").to_string(),
            (Some(r), None) => range_text(r),
        }
    }

    fn paint(&mut self, env: &Env) {
        let window_focus = self.d.win.has_focus();
        let p = Paint {
            l: &self.l,
            report: self.report.as_ref(),
            by: self.by,
            kind: self.kind,
            choice: self.choice,
            rows: &self.rows,
            top: &self.top,
            forgotten: &self.forgotten,
            recent: &self.recent,
            buttons: &self.buttons,
            create_enabled: [self.create_enabled(0), self.create_enabled(1)],
            hover: self.hover,
            pressed: self.pressed,
            bar_hover: self.bar_hover,
            focus: window_focus.then_some(self.focus),
            cues: self.cues,
            status: self.status(),
            failed: self
                .error
                .as_ref()
                .filter(|_| self.report.is_none())
                .map(|e| t!("dialog.stats.failed", error = e)),
            size: (self.d.w, self.d.h),
            scale: self.d.scale,
        };
        self.d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

// -- Painting -----------------------------------------------------------------------

struct Paint<'a> {
    l: &'a Layout,
    report: Option<&'a Report>,
    /// The chosen period and measure (the report may still be the previous one's;
    /// the charts follow the measure at once).
    choice: Choice,
    by: By,
    kind: TopKind,
    rows: &'a [TopRow],
    top: &'a LineList,
    forgotten: &'a LineList,
    recent: &'a LineList,
    buttons: &'a Buttons,
    create_enabled: [bool; 2],
    hover: Option<Hit>,
    pressed: Option<Hit>,
    bar_hover: Option<(Chart, usize)>,
    focus: Option<Focus>,
    cues: bool,
    status: String,
    /// The first report could not be read: why.
    failed: Option<String>,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let cx = Ctx::new(c, t, p.scale);
    let l = p.l;
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    let ring = |f: Focus| p.cues && p.focus == Some(f);
    let selected = Choice::ALL.iter().position(|&ch| ch == p.choice);
    paint_segments(
        &cx,
        &l.period,
        &Choice::ALL.map(period_label),
        selected,
        |i| p.hover == Some(Hit::Period(i)),
        ring(Focus::Period),
    );
    cx.text(t!("dialog.stats.by"), l.by_label, t.text);
    paint_segments(
        &cx,
        &l.by,
        &[by_label(By::Listens), by_label(By::Time)],
        Some(usize::from(p.by == By::Time)),
        |i| p.hover == Some(Hit::By(i)),
        ring(Focus::By),
    );
    let tiles = tile_texts(p.report.map(|r| &r.summary));
    for (r, (label, value)) in l.tiles.iter().zip(tiles.iter()) {
        paint_tile(&cx, *r, label, value);
    }
    match (p.report, &p.failed) {
        (Some(r), _) => match empty_texts(r) {
            Some((title, body)) => paint_message(&cx, l.main, title, body),
            None => {
                paint_top(&cx, p, r);
                paint_charts(&cx, p, r);
            }
        },
        (None, Some(failed)) => paint_message(&cx, l.main, "", failed),
        (None, None) => paint_message(&cx, l.main, t!("dialog.stats.reading"), ""),
    }
    paint_rediscover(&cx, p);
    cx.text(&p.status, l.status, t.text_secondary);
    let button_focus = match p.focus {
        Some(Focus::Button(i)) if p.cues => Some(i),
        _ => None,
    };
    p.buttons.draw(&cx, button_focus);
}

/// Option buttons: the selected one pressed, the keyboard ring on it.
fn paint_segments(
    cx: &Ctx,
    rects: &[Rect],
    labels: &[&str],
    selected: Option<usize>,
    hover: impl Fn(usize) -> bool,
    focused: bool,
) {
    for (i, (r, label)) in rects.iter().zip(labels).enumerate() {
        let on = selected == Some(i);
        let look = ButtonLook {
            hover: hover(i) && !on,
            pressed: on,
            focused: focused && on,
            default: false,
            disabled: false,
        };
        controls::draw_button(cx, *r, label, look);
    }
}

fn paint_tile(cx: &Ctx, r: Rect, label: &str, value: &str) {
    let (t, c) = (cx.t, cx.c);
    c.fill(r, t.surface);
    c.frame(r, t.line, 1);
    let x = r.x + cx.px(TILE_PAD);
    let w = (r.w - 2 * cx.px(TILE_PAD)).max(0);
    c.text(
        label,
        Rect::new(x, r.y + cx.px(7), w, cx.px(16)),
        &cx.style(t.text_secondary),
    );
    c.text(
        value,
        Rect::new(x, r.y + cx.px(25), w, cx.px(LINE_H)),
        &cx.style_w(t.text, W_SEMIBOLD).tnum(true),
    );
}

/// The empty state (or the wait for the first report): a title and a few
/// wrapped lines, either may be blank, in the middle of `area`.
fn paint_message(cx: &Ctx, area: Rect, title: &str, body: &str) {
    let (t, c) = (cx.t, cx.c);
    c.fill(area, t.surface);
    c.frame(area, t.line, 1);
    let width = (area.w.min(cx.px(560)) - 2 * cx.px(16)).max(0);
    let lines = super::about::wrap(body, width, |s| cx.measure(s, W_REGULAR));
    let lh = cx.px(LINE_H);
    let head = if title.is_empty() { 0 } else { lh + cx.px(8) };
    let total = head + lines.len() as i32 * lh;
    let x = area.x + (area.w - width) / 2;
    let mut y = area.y + ((area.h - total) / 2).max(cx.px(8));
    if !title.is_empty() {
        c.text(
            title,
            Rect::new(x, y, width, lh),
            &cx.style_w(t.text, W_SEMIBOLD).align(Align::Center),
        );
    }
    y += head;
    let style = cx.style(t.text_secondary).align(Align::Center);
    for line in &lines {
        c.text(line, Rect::new(x, y, width, lh), &style);
        y += lh;
    }
}

/// A name, and after it a second one in the secondary colour when there is room.
fn paint_name(cx: &Ctx, r: Rect, name: &str, sub: &str, main: Color, second: Color) {
    cx.text(name, r, main);
    if sub.is_empty() {
        return;
    }
    let x = r.x + cx.measure(name, W_REGULAR) + cx.px(8);
    if x + cx.px(24) < r.right() {
        cx.text(sub, Rect::new(x, r.y, r.right() - x, r.h), second);
    }
}

fn paint_top(cx: &Ctx, p: &Paint, r: &Report) {
    let (t, c, s) = (cx.t, cx.c, cx.s);
    let l = p.l;
    let selected = TopKind::ALL.iter().position(|&k| k == p.kind);
    paint_segments(
        cx,
        &l.tabs,
        &TopKind::ALL.map(tab_label),
        selected,
        |i| p.hover == Some(Hit::Tab(i)),
        p.cues && p.focus == Some(Focus::Tabs),
    );
    // Column titles over the rows' columns (the scrollbar keeps its place).
    c.fill(l.head, t.header_bg);
    c.frame(l.head, t.line, 1);
    let rows = p.top.rows_rect();
    let cols = columns(Rect::new(rows.x, l.head.y, rows.w, l.head.h), s);
    let (name, first, second) = top_headers(p.kind);
    let lead = lead_column(p.kind, r.by);
    let head = |bold: bool| {
        if bold {
            cx.style_w(t.text_header, W_SEMIBOLD)
        } else {
            cx.style(t.text_header)
        }
    };
    c.text("#", cols.rank, &head(false).align(Align::Right));
    c.text(name, cols.name, &head(false));
    c.text(first, cols.first, &head(lead == 0).align(Align::Right));
    c.text(second, cols.second, &head(lead == 1).align(Align::Right));
    let focused = p.focus == Some(Focus::List(ListId::Top));
    p.top.draw(cx, focused, |_| (String::new(), String::new()));
    c.push_clip(rows);
    for (i, rr) in p.top.visible() {
        let Some(row) = p.rows.get(i) else {
            continue;
        };
        let selected = p.top.selected == Some(i);
        // As the list's own rows: the selection's text colour on a selection.
        let (main_c, second_c) = if selected && focused {
            (t.selection_text, t.selection_text)
        } else if selected {
            (t.text, t.text)
        } else {
            (t.text, t.text_secondary)
        };
        let cols = columns(rr, s);
        c.text(
            &row.rank,
            cols.rank,
            &cx.style(second_c).align(Align::Right).tnum(true),
        );
        paint_name(cx, cols.name, &row.name, &row.sub, main_c, second_c);
        let (first_c, other_c) = if lead == 0 {
            (main_c, second_c)
        } else {
            (second_c, main_c)
        };
        c.text(
            &row.first,
            cols.first,
            &cx.style(first_c).align(Align::Right).tnum(true),
        );
        c.text(
            &row.second,
            cols.second,
            &cx.style(other_c).align(Align::Right).tnum(true),
        );
    }
    c.pop_clip();
    if p.rows.is_empty() {
        let style = cx.style(t.text_secondary).align(Align::Center);
        c.text(top_empty(p.kind), p.top.rect.inset_all(cx.px(12)), &style);
    }
}

fn paint_charts(cx: &Ctx, p: &Paint, r: &Report) {
    for (k, &chart) in Chart::ALL.iter().enumerate() {
        let hover = p.bar_hover.filter(|(c, _)| *c == chart).map(|(_, i)| i);
        let chart_p = ChartPaint {
            title: chart_title(chart, r.choice.daily(), p.by),
            values: chart_values(r, chart, p.by),
            labels: axis_labels(r, chart),
            hover,
            info: hover
                .map(|i| hover_text(r, chart, i, p.by))
                .unwrap_or_default(),
            by: p.by,
        };
        paint_chart(cx, p.l.titles[k], p.l.panels[k], &chart_p);
    }
}

struct ChartPaint {
    title: &'static str,
    values: Vec<u64>,
    labels: Vec<(usize, String, bool)>,
    hover: Option<usize>,
    /// The hovered bar's text.
    info: String,
    by: By,
}

fn paint_chart(cx: &Ctx, title_r: Rect, panel: Rect, ch: &ChartPaint) {
    let (t, c) = (cx.t, cx.c);
    c.text(ch.title, title_r, &cx.style_w(t.text, W_SEMIBOLD));
    c.fill(panel, t.surface);
    c.frame(panel, t.line, 1);
    let plot = plot_rect(panel, cx.s);
    if plot.w <= 0 || plot.h <= 0 {
        return;
    }
    let n = ch.values.len();
    let max = ch.values.iter().copied().max().unwrap_or(0);
    // The row above the bars: the largest value (and its guide line) on the
    // left, the hovered bar on the right.
    let top_row = Rect::new(plot.x, panel.y + cx.px(4), plot.w, cx.px(16));
    let info_w = if ch.info.is_empty() {
        0
    } else {
        cx.measure(&ch.info, W_REGULAR) + cx.px(12)
    };
    if max > 0 {
        let label = axis_text(max, ch.by);
        if cx.measure(&label, W_REGULAR) + info_w <= top_row.w {
            c.text(&label, top_row, &cx.style(t.text_secondary).tnum(true));
        }
        c.fill(Rect::new(plot.x, plot.y, plot.w, 1), t.line_soft);
    }
    if let Some(i) = ch.hover {
        c.fill(slot_rect(plot, n, i), t.hover_row);
        c.text(&ch.info, top_row, &cx.style(t.text).align(Align::Right));
    }
    let heights = bar_heights(&ch.values, plot.h);
    for (i, bar) in bar_rects(plot, &heights).into_iter().enumerate() {
        if bar.h > 0 {
            let color = if ch.hover == Some(i) {
                t.accent_hover
            } else {
                t.accent
            };
            c.fill(bar, color);
        }
    }
    c.fill(Rect::new(plot.x, plot.bottom(), plot.w, 1), t.line);
    let label_y = plot.bottom() + cx.px(3);
    let label_h = cx.px(AXIS_H - 4);
    let measure = |s: &str| cx.measure(s, W_REGULAR);
    let style = cx.style(t.text_secondary).align(Align::Center);
    // Drawn a little wider than measured, centred, so rounding never trims them.
    let slack = cx.px(3);
    for (r, text) in fitted_labels(&ch.labels, plot, n, &measure, cx.px(3)) {
        let at = Rect::new(r.x - slack, label_y, r.w + 2 * slack, label_h);
        c.text(&text, at, &style);
    }
}

fn paint_rediscover(cx: &Ctx, p: &Paint) {
    let (t, c) = (cx.t, cx.c);
    let l = p.l;
    let clock = p.report.map_or_else(Clock::default, |r| r.clock);
    let parts = [
        (
            t!("dialog.stats.forgotten"),
            p.forgotten,
            ListId::Forgotten,
            t!("dialog.stats.no_forgotten"),
        ),
        (
            t!("dialog.stats.recent"),
            p.recent,
            ListId::Recent,
            t!("dialog.stats.no_recent"),
        ),
    ];
    for (k, (title, list, id, empty)) in parts.into_iter().enumerate() {
        c.text(title, l.redis_titles[k], &cx.style_w(t.text, W_SEMIBOLD));
        let hover = p.hover == Some(Hit::Create(k));
        let look = ButtonLook {
            hover,
            pressed: hover && p.pressed == Some(Hit::Create(k)),
            focused: p.cues && p.focus == Some(Focus::Create(k)),
            default: false,
            disabled: !p.create_enabled[k],
        };
        controls::draw_button(cx, l.create[k], t!("dialog.stats.create"), look);
        let tracks: &[TrackInfo] = match p.report {
            Some(r) if k == 0 => &r.forgotten,
            Some(r) => &r.recent,
            None => &[],
        };
        // Forgotten favourites: when they were last played; new tracks: when
        // they were added.
        list.draw(cx, p.focus == Some(Focus::List(id)), |i| {
            tracks
                .get(i)
                .map(|tr| {
                    let when = if k == 0 { tr.last_played } else { tr.added };
                    (super::convert::track_name(tr), iso_date(clock, when))
                })
                .unwrap_or_default()
        });
        if list.len == 0 && p.report.is_some() {
            let style = cx.style(t.text_secondary).align(Align::Center);
            c.text(empty, list.rect.inset_all(cx.px(12)), &style);
        }
    }
}

// -- Snapshots ----------------------------------------------------------------------

/// The window at `size` (96 DPI) over `report` (`None`: still reading) with top
/// list `kind` and chart bar `hover` hovered; the top list has the keyboard and
/// its first row is selected.
fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    size: (i32, i32),
    report: Option<&Report>,
    kind: TopKind,
    hover: Option<(Chart, usize)>,
) -> SysResult<BitmapTarget> {
    let (w, h) = (px(size.0, scale), px(size.1, scale));
    let mut buttons = Buttons::new(&button_labels(), None);
    let l = compute_layout(gfx, (w, h), scale, &mut buttons);
    let has_data = report.is_some_and(|r| empty_texts(r).is_none());
    let rows = match report {
        Some(r) if has_data => top_rows(kind, ranked(r, kind)),
        _ => Vec::new(),
    };
    let mut top = LineList::new(None);
    top.set_rect(l.top, scale);
    top.set_len(rows.len());
    if !rows.is_empty() {
        top.select(0);
    }
    let mut forgotten = LineList::new(None);
    forgotten.set_rect(l.lists[0], scale);
    forgotten.set_len(report.map_or(0, |r| r.forgotten.len()));
    let mut recent = LineList::new(None);
    recent.set_rect(l.lists[1], scale);
    recent.set_len(report.map_or(0, |r| r.recent.len()));
    let (list, sel) = if has_data {
        (ListId::Top, Some(0))
    } else {
        (ListId::Recent, None)
    };
    buttons.disabled = vec![
        report.and_then(|r| playable(r, kind, list, sel)).is_none(),
        report.and_then(|r| sendable(r, kind, list, sel)).is_none(),
        false,
    ];
    let create_enabled = [
        report.is_some_and(|r| !r.forgotten.is_empty()),
        report.is_some_and(|r| !r.recent.is_empty()),
    ];
    let p = Paint {
        l: &l,
        report,
        choice: report.map_or_else(Choice::default, |r| r.choice),
        by: report.map_or(By::Listens, |r| r.by),
        kind,
        rows: &rows,
        top: &top,
        forgotten: &forgotten,
        recent: &recent,
        buttons: &buttons,
        create_enabled,
        hover: None,
        pressed: None,
        bar_hover: hover,
        focus: Some(Focus::List(list)),
        cues: false,
        status: report.map(range_text).unwrap_or_default(),
        failed: None,
        size: (w, h),
        scale,
    };
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| paint(c, t, &p))?;
    Ok(target)
}

/// Snapshot mode (`--dialog stats[:page]`, Faz 29) over the demo library with a
/// year of made-up listening as of 14 December 2026 (`statistics::demo_db`).
/// `page` is a `+`-separated list of: a period (`week`, `month` (the default),
/// `year`, `last-year`, `all`), `time` (listening time instead of listens), a top
/// list (`albums`, `tracks`, `genres`, `skipped`), `hover` (the busiest hour's
/// bar hovered), `empty` (no history at all), `quiet` (two months later, nothing
/// heard since), `reading` (no report yet) or `min` (the window at its smallest).
pub fn demo_snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    library: &[TrackInfo],
    page: &str,
) -> SysResult<BitmapTarget> {
    let (mut choice, mut by, mut kind) = (Choice::Month, By::Listens, TopKind::Artists);
    let (mut hover, mut history, mut reading, mut quiet) = (false, true, false, false);
    let mut size = SIZE;
    for token in page.split('+').map(|s| s.trim().to_ascii_lowercase()) {
        match token.as_str() {
            "week" => choice = Choice::Week,
            "month" => choice = Choice::Month,
            "year" => choice = Choice::ThisYear,
            "last-year" => choice = Choice::LastYear,
            "all" => choice = Choice::AllTime,
            "time" => by = By::Time,
            "albums" => kind = TopKind::Albums,
            "tracks" => kind = TopKind::Tracks,
            "genres" => kind = TopKind::Genres,
            "skipped" => kind = TopKind::Skipped,
            "hover" => hover = true,
            "empty" => history = false,
            "quiet" => quiet = true,
            "min" => size = MIN,
            "reading" => reading = true,
            _ => {}
        }
    }
    let db = statistics::demo_db(library, history).map_err(crate::sys::SysError::msg)?;
    let mut clock = statistics::demo_clock();
    if quiet {
        clock = Clock::new(clock.now + 60 * 86_400, clock.utc_offset);
    }
    let req = Request {
        seq: 1,
        choice,
        by,
        clock,
    };
    let report = statistics::build_report(&db, &req).map_err(crate::sys::SysError::msg)?;
    let busiest = chart_values(&report, Chart::Hours, by)
        .iter()
        .enumerate()
        .max_by_key(|(i, v)| (**v, std::cmp::Reverse(*i)))
        .map(|(i, _)| (Chart::Hours, i));
    let hover = busiest.filter(|_| hover);
    let report = (!reading).then_some(&report);
    snapshot(gfx, t, scale, size, report, kind, hover)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::statistics::{demo_clock, demo_db, Bucket};
    use crate::i18n::Lang;

    fn library() -> Vec<TrackInfo> {
        let demo = crate::app::fixture::build();
        demo.store.iter().map(|t| (**t).clone()).collect()
    }

    fn report(choice: Choice, by: By, history: bool) -> Report {
        let db = demo_db(&library(), history).expect("demo db");
        let req = Request {
            seq: 1,
            choice,
            by,
            clock: demo_clock(),
        };
        statistics::build_report(&db, &req).expect("report")
    }

    fn totals(listens: u64, ms: u64) -> Totals {
        Totals {
            listens,
            plays: listens,
            skips: 0,
            listened_ms: ms,
        }
    }

    #[test]
    fn tiles_and_measures() {
        let reading = tile_texts(None);
        assert!(reading
            .iter()
            .all(|(label, v)| !label.is_empty() && v == DASH));
        let s = Summary {
            totals: Totals {
                listens: 1_234,
                plays: 1_100,
                skips: 56,
                listened_ms: 3_725_000,
            },
            tracks: 321,
            artists: 45,
            albums: 67,
            active_days: 28,
            first: 1,
            last: 2,
        };
        let tiles = tile_texts(Some(&s));
        let values: Vec<&str> = tiles.iter().map(|(_, v)| v.as_str()).collect();
        assert_eq!(values, ["1:02:05", "1,234", "321", "45", "67", "28", "56"]);
        assert_eq!(tiles[0].0, "Listening time");
        assert_eq!(tiles[6].0, "Skips");
        assert_eq!(measure_text(&totals(1, 0), By::Listens), "1 listen");
        assert_eq!(
            measure_text(&totals(1_500, 0), By::Listens),
            "1,500 listens"
        );
        assert_eq!(measure_text(&totals(3, 61_000), By::Time), "1:01");
        assert_eq!(
            crate::i18n::plural_in(Lang::Tr, "dialog.stats.listens", 1),
            "{count} dinleme"
        );
        assert_eq!(axis_text(25, By::Listens), "25");
        assert_eq!(axis_text(7_200_000, By::Time), "2:00:00");
    }

    #[test]
    fn top_rows_and_headers() {
        let artist = Ranked {
            name: "Northern Static".into(),
            totals: Totals {
                listens: 1_204,
                plays: 1_100,
                skips: 9,
                listened_ms: 3_725_000,
            },
            tracks: 12,
            ..Ranked::default()
        };
        let track = Ranked {
            name: "Harbour Lights".into(),
            artist: "Northern Static".into(),
            key: r"C:\Music\x.flac#0".into(),
            totals: Totals {
                listens: 3,
                plays: 3,
                skips: 14,
                listened_ms: 900_000,
            },
            tracks: 1,
            ..Ranked::default()
        };
        let rows = top_rows(TopKind::Artists, &[artist.clone(), artist.clone()]);
        assert_eq!(
            rows[1],
            TopRow {
                rank: "2".into(),
                name: "Northern Static".into(),
                sub: String::new(),
                first: "1,204".into(),
                second: "1:02:05".into(),
            }
        );
        let rows = top_rows(TopKind::Skipped, std::slice::from_ref(&track));
        assert_eq!(
            (rows[0].first.as_str(), rows[0].second.as_str()),
            ("14", "3")
        );
        assert_eq!(rows[0].sub, "Northern Static");
        assert_eq!(top_headers(TopKind::Skipped), ("Track", "Skips", "Listens"));
        assert_eq!(top_headers(TopKind::Albums), ("Album", "Listens", "Time"));
        assert_eq!(lead_column(TopKind::Artists, By::Time), 1);
        assert_eq!(lead_column(TopKind::Skipped, By::Time), 0);
        let album = Ranked {
            name: "Low Tide Radio".into(),
            artist: "Northern Static".into(),
            ..Ranked::default()
        };
        assert_eq!(
            album_name(&album),
            "Northern Static \u{2013} Low Tide Radio"
        );
        let unknown = Ranked {
            name: "Demos".into(),
            ..Ranked::default()
        };
        assert_eq!(album_name(&unknown), "Demos");
    }

    #[test]
    fn chart_scaling() {
        assert_eq!(bar_heights(&[0, 5, 10], 100), [0, 50, 100]);
        // Small values still show; nothing to scale gives nothing.
        assert_eq!(bar_heights(&[1, 1_000], 100), [2, 100]);
        assert_eq!(bar_heights(&[0, 0], 100), [0, 0]);
        assert_eq!(bar_heights(&[3], 0), [0]);
        let plot = Rect::new(10, 20, 240, 100);
        let bars = bar_rects(plot, &bar_heights(&[2; 24], 100));
        assert_eq!(bars.len(), 24);
        assert_eq!(bars[0], Rect::new(11, 20, 7, 100));
        assert!(bars.windows(2).all(|b| b[0].right() < b[1].x));
        assert!(bars
            .iter()
            .all(|b| b.x >= plot.x && b.right() <= plot.right()));
        assert_eq!(slot_rect(plot, 24, 23).right(), plot.right());
        // Labels that would overlap are dropped, majors kept first.
        let labels = vec![
            (0, "AAAA".to_string(), false),
            (1, "BBBB".to_string(), true),
            (5, "CCCC".to_string(), false),
        ];
        let kept = fitted_labels(
            &labels,
            Rect::new(0, 0, 60, 10),
            6,
            &|s| s.len() as i32 * 5,
            2,
        );
        let texts: Vec<&str> = kept.iter().map(|(_, s)| s.as_str()).collect();
        assert_eq!(texts, ["BBBB", "CCCC"]);
        assert!(kept.iter().all(|(r, _)| r.x >= 0 && r.right() <= 60));
    }

    #[test]
    fn axis_labels_and_hover_texts() {
        let mut r = report(Choice::Week, By::Listens, true);
        let days = axis_labels(&r, Chart::Timeline);
        assert_eq!(days.len(), 7);
        // 14 December 2026 is a Monday.
        assert_eq!(days[6], (6, "Mon".to_string(), true));
        let hours = axis_labels(&r, Chart::Hours);
        assert_eq!(hours.len(), 8);
        assert!(hours[2].2 && !hours[1].2, "{hours:?}");
        r.timeline[6].totals = totals(12, 0);
        assert_eq!(
            hover_text(&r, Chart::Timeline, 6, By::Listens),
            "Mon Dec 14 \u{00B7} 12 listens"
        );
        r.hours[18] = totals(1, 3_723_000);
        assert_eq!(
            hover_text(&r, Chart::Hours, 18, By::Time),
            "18:00\u{2013}19:00 \u{00B7} 1:02:03"
        );
        assert_eq!(hover_text(&r, Chart::Hours, 99, By::Time), "");
        let month = report(Choice::Month, By::Listens, true);
        let labels = axis_labels(&month, Chart::Timeline);
        assert_eq!(labels.last(), Some(&(29, "Dec 14".to_string(), true)));
        assert_eq!(labels.first(), Some(&(1, "Nov 16".to_string(), true)));
        let year = report(Choice::ThisYear, By::Listens, true);
        let labels = axis_labels(&year, Chart::Timeline);
        assert_eq!(labels.len(), 12);
        assert_eq!(labels[0].1, "Jan");
        assert_eq!(
            hover_text(&year, Chart::Timeline, 11, By::Listens)
                .split(' ')
                .take(2)
                .collect::<Vec<_>>(),
            ["Dec", "2026"]
        );
        let mut all = year.clone();
        all.choice = Choice::AllTime;
        all.period = Period::AllTime;
        all.timeline.insert(
            0,
            Bucket {
                date: Date::new(2025, 12, 1),
                totals: Totals::default(),
            },
        );
        let labels = axis_labels(&all, Chart::Timeline);
        assert_eq!(labels[0], (0, "2025".to_string(), true));
        assert_eq!(labels[1], (1, "2026".to_string(), true));
        assert_eq!(labels[2], (2, "Feb".to_string(), false));
        // Turkish: the day before the month, its own short names.
        assert_eq!(
            crate::i18n::text_in(Lang::Tr, "dialog.stats.day_month"),
            "{day} {month}"
        );
        assert_eq!(crate::i18n::text_in(Lang::Tr, "dialog.stats.mon"), "Pzt");
        assert_eq!(crate::i18n::text_in(Lang::Tr, "dialog.stats.aug"), "Ağu");
    }

    #[test]
    fn empty_states() {
        let none = report(Choice::Month, By::Listens, false);
        assert_eq!(
            empty_texts(&none).map(|(title, _)| title),
            Some("No listening history yet")
        );
        let full = report(Choice::Month, By::Listens, true);
        assert_eq!(empty_texts(&full), None);
        let mut quiet = full.clone();
        quiet.summary = Summary::default();
        let (title, body) = empty_texts(&quiet).expect("nothing in the period");
        assert_eq!(title, "Nothing played in this period");
        assert!(!body.is_empty());
        assert_eq!(range_text(&full), "2026-11-15 \u{2013} 2026-12-14");
        for key in [
            "dialog.stats.empty_title",
            "dialog.stats.empty_body",
            "dialog.stats.period_empty_title",
            "dialog.stats.title",
        ] {
            assert_ne!(
                crate::i18n::text_in(Lang::Tr, key),
                crate::i18n::text_in(Lang::En, key)
            );
        }
    }

    #[test]
    fn play_and_send_targets() {
        let mut r = report(Choice::Month, By::Listens, true);
        // Artists, albums and genres go to a playlist; they do not play.
        assert_eq!(playable(&r, TopKind::Artists, ListId::Top, Some(0)), None);
        let top = r.artists[0].name.clone();
        assert_eq!(
            sendable(&r, TopKind::Artists, ListId::Top, Some(0)),
            Some(Sending::Group(Group::Artist(top.clone()), top))
        );
        assert_eq!(sendable(&r, TopKind::Artists, ListId::Top, None), None);
        let album = r.albums[0].clone();
        assert_eq!(
            sendable(&r, TopKind::Albums, ListId::Top, Some(0)),
            Some(Sending::Group(
                Group::Album {
                    artist: album.artist.clone(),
                    album: album.name.clone(),
                },
                album_name(&album)
            ))
        );
        match sendable(&r, TopKind::Genres, ListId::Top, Some(0)) {
            Some(Sending::Group(Group::Genre(g), name)) => assert_eq!(g, name),
            other => panic!("{other:?}"),
        }
        // Tracks play from the chosen one; the whole list goes to a playlist.
        let (tracks, start) =
            playable(&r, TopKind::Tracks, ListId::Top, Some(2)).expect("top tracks");
        assert_eq!((tracks.len(), start), (r.tracks.len(), 2));
        assert_eq!(tracks[2].title, r.tracks[2].name);
        match sendable(&r, TopKind::Tracks, ListId::Top, None) {
            Some(Sending::Tracks(t, name)) => {
                assert_eq!(t.len(), r.tracks.len());
                assert_eq!(name, "Top tracks \u{00B7} Last 30 days");
            }
            other => panic!("{other:?}"),
        }
        // A track the library lost is left out (and cannot be chosen).
        r.track_rows[0] = None;
        assert_eq!(playable(&r, TopKind::Tracks, ListId::Top, Some(0)), None);
        let (tracks, start) =
            playable(&r, TopKind::Tracks, ListId::Top, Some(2)).expect("top tracks");
        assert_eq!((tracks.len(), start), (r.tracks.len() - 1, 1));
        // The rediscover lists.
        assert_eq!(
            playable(&r, TopKind::Artists, ListId::Forgotten, Some(1)),
            Some((r.forgotten.clone(), 1))
        );
        match sendable(&r, TopKind::Artists, ListId::Recent, None) {
            Some(Sending::Tracks(t, name)) => {
                assert_eq!(t, r.recent);
                assert_eq!(name, "Recently added \u{00B7} Last 30 days");
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            sendable(&r, TopKind::Skipped, ListId::Forgotten, None),
            Some(Sending::Tracks(_, name)) if name == "Forgotten favorites"
        ));
        // Nothing heard: no top list, no forgotten favourites; new tracks play.
        let none = report(Choice::Month, By::Listens, false);
        assert_eq!(sendable(&none, TopKind::Tracks, ListId::Top, Some(0)), None);
        assert_eq!(
            sendable(&none, TopKind::Artists, ListId::Forgotten, None),
            None
        );
        assert_eq!(
            playable(&none, TopKind::Artists, ListId::Recent, Some(0)).map(|(t, i)| (t.len(), i)),
            Some((18, 0))
        );
        assert_eq!(
            crate::i18n::text_in(Lang::Tr, "dialog.stats.playlist_top"),
            "En çok dinlenenler \u{00B7} {period}"
        );
    }

    #[test]
    fn every_text_is_there() {
        let mut all: Vec<String> = Vec::new();
        all.extend(Choice::ALL.map(period_label).iter().map(|s| s.to_string()));
        all.extend(TopKind::ALL.map(tab_label).iter().map(|s| s.to_string()));
        all.extend(button_labels().iter().map(|s| s.to_string()));
        all.extend((0..7).map(|d| weekday_short(d).to_string()));
        all.extend((1..=12).map(|m| month_short(m).to_string()));
        for k in TopKind::ALL {
            let (a, b, c) = top_headers(k);
            all.extend([a, b, c, top_empty(k)].map(String::from));
        }
        for chart in Chart::ALL {
            for daily in [true, false] {
                for by in [By::Listens, By::Time] {
                    all.push(chart_title(chart, daily, by).into());
                }
            }
        }
        all.extend([by_label(By::Listens), by_label(By::Time)].map(String::from));
        for key in [
            t!("dialog.stats.title"),
            t!("dialog.stats.by"),
            t!("dialog.stats.reading"),
            t!("dialog.stats.forgotten"),
            t!("dialog.stats.recent"),
            t!("dialog.stats.create"),
            t!("dialog.stats.no_forgotten"),
            t!("dialog.stats.no_recent"),
            t!("dialog.stats.no_tracks"),
            t!("dialog.stats.playlist_forgotten"),
        ] {
            all.push(key.into());
        }
        all.push(t!("dialog.stats.failed", error = "x"));
        all.push(t!("dialog.stats.playlist_top", period = "x"));
        all.push(t!("dialog.stats.playlist_skipped", period = "x"));
        all.push(t!("dialog.stats.playlist_recent", period = "x"));
        all.push(day_month(Date::new(2026, 1, 2)));
        all.push(month_year(Date::new(2026, 1, 2)));
        for text in all {
            assert!(!text.is_empty() && !text.contains("dialog."), "{text}");
        }
    }

    #[test]
    fn the_layout_fits_at_the_smallest_size() {
        let com = crate::sys::com::ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        for (size, s) in [(MIN, 1.0), (SIZE, 1.0), (SIZE, 1.5)] {
            let (w, h) = (px(size.0, s), px(size.1, s));
            let mut buttons = Buttons::new(&button_labels(), None);
            let l = compute_layout(&gfx, (w, h), s, &mut buttons);
            let inside = |r: &Rect| r.x >= 0 && r.y >= 0 && r.right() <= w && r.bottom() <= h;
            assert!(l.period.iter().chain(&l.by).chain(&l.tiles).all(inside));
            let last_period = l.period.last().copied().unwrap_or_default();
            assert!(last_period.right() < l.by_label.x, "{size:?} × {s}");
            let last_tab = l.tabs.last().copied().unwrap_or_default();
            assert!(last_tab.right() <= l.head.right(), "{size:?} × {s}");
            assert!(l.top.bottom() <= l.redis_titles[0].y);
            assert_eq!(l.panels[2].bottom(), l.top.bottom());
            assert!(l.lists[1].bottom() < buttons.rects[0].y);
            assert!(l.status.right() < buttons.rects[0].x);
            assert!(plot_rect(l.panels[1], s).h > px(40, s));
        }
        drop(com);
    }

    #[test]
    fn the_library_menu_opens_the_window() {
        use crate::app::commands::{Cmd, KeyMap};
        use crate::app::menus::{in_lang, menubar, MenuEnv};
        use crate::app::model::{Model, PlayStatus};
        use crate::ui::menu::Action as MenuAction;
        use crate::ui::state::UiState;
        use crate::ui::theme::{SystemTheme, ThemeMode};
        let m = Model::demo(PlayStatus::Stopped);
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let keys = KeyMap::defaults();
        let e = MenuEnv {
            m: &m,
            u: &u,
            keys: &keys,
            always_on_top: false,
            exclusive: false,
            crossfeed: false,
            devices: &[],
            device: None,
            asio: &[],
            asio_device: None,
            can_undo: false,
            can_redo: false,
            lyrics_visible: false,
            sleep_left_ms: None,
            quick_tags: &[],
        };
        for (lang, label) in [
            (Lang::En, "Listening st&atistics\u{2026}"),
            (Lang::Tr, "Dinleme &istatistikleri\u{2026}"),
        ] {
            let menu = in_lang(lang, || menubar(4, &e));
            let item = menu
                .items
                .iter()
                .find(|i| i.action == MenuAction::Cmd(Cmd::ListeningStats))
                .expect("Library › Listening statistics…");
            assert_eq!(item.label, label);
            assert!(item.enabled);
        }
        assert_eq!(
            Cmd::from_id("library.statistics"),
            Some(Cmd::ListeningStats)
        );
        assert_eq!(Cmd::ListeningStats.id(), Some("library.statistics"));
        assert_eq!(keys.label_for(Cmd::ListeningStats), "", "no default key");
    }
}

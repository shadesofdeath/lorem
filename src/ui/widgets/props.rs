//! Properties panel of layout A (§7.4): Name/Value table of the selection.

use crate::geom::{px, Rect};
use crate::library::track::{format_duration, TrackInfo};
use crate::ui::draw::{Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::fmt::format_size;
use crate::{t, tn};

type FieldFn<'f> = &'f dyn Fn(&TrackInfo) -> String;

/// The value of a field that differs between the selected files. This English
/// form is the marker the tag editor keeps (`app::tagedit`); the interface shows
/// [`multiple`].
pub const MULTIPLE: &str = "\u{00AB}multiple values\u{00BB}";

/// `«multiple values»` in the interface language (§18).
pub fn multiple() -> &'static str {
    t!("props.multiple")
}

/// The interface name of a tag field (§18): the standard fields
/// (`tags::fields::STANDARD`) are translated, other names (custom fields such as
/// `LABEL`) show as they are. Tags and the tag editor keep the English names.
pub fn field_label(name: &str) -> &str {
    match name {
        "Artist" => t!("field.artist"),
        "Title" => t!("field.title"),
        "Album" => t!("field.album"),
        "Date" => t!("field.date"),
        "Genre" => t!("field.genre"),
        "Track number" => t!("field.track_number"),
        "Total tracks" => t!("field.total_tracks"),
        "Album artist" => t!("field.album_artist"),
        "Disc number" => t!("field.disc_number"),
        "Total discs" => t!("field.total_discs"),
        "Composer" => t!("field.composer"),
        "Comment" => t!("field.comment"),
        _ => name,
    }
}

/// The standard field a typed name stands for in the interface language
/// (Properties › Add field: "Sanatçı" → "Artist" in Turkish); case is ignored
/// with the Turkish İ/ı rules. `None` for any other name.
pub fn field_from_label(label: &str) -> Option<&'static str> {
    let want = crate::i18n::to_lower(label.trim());
    crate::tags::fields::STANDARD
        .iter()
        .copied()
        .find(|n| crate::i18n::to_lower(field_label(n)) == want)
}
pub const NAME_COL: i32 = 88;
pub const ROW_H: i32 = 19;
pub const HEADER_H: i32 = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PropRow {
    Group(&'static str),
    Field(&'static str, String),
}

fn same_or_multiple<'a>(tracks: &[&'a TrackInfo], f: impl Fn(&'a TrackInfo) -> String) -> String {
    let mut it = tracks.iter();
    let Some(first) = it.next() else {
        return String::new();
    };
    let v = f(first);
    for t in it {
        if f(t) != v {
            return multiple().to_string();
        }
    }
    v
}

/// Rows for the given selection (empty = nothing selected).
pub fn rows(tracks: &[&TrackInfo]) -> Vec<PropRow> {
    if tracks.is_empty() {
        return Vec::new();
    }
    let num = |n: u32| if n == 0 { String::new() } else { n.to_string() };
    let multi = tracks.len() > 1;
    let mut out = vec![PropRow::Group(t!("props.metadata"))];
    let fields: [(&'static str, FieldFn); 7] = [
        (t!("field.artist"), &|t| t.artist.clone()),
        (t!("field.title"), &|t| t.display_title()),
        (t!("field.album"), &|t| t.album.clone()),
        (t!("field.date"), &|t| t.date.clone()),
        (t!("field.genre"), &|t| t.genre.clone()),
        (t!("field.track_number"), &|t| num(t.track_no)),
        (t!("field.total_tracks"), &|t| num(t.track_total)),
    ];
    for (name, f) in fields {
        out.push(PropRow::Field(name, same_or_multiple(tracks, f)));
    }
    // Faz 44: tempo and key, only when a track has them.
    if tracks.iter().any(|t| t.bpm.is_some()) {
        out.push(PropRow::Field(
            t!("list.col_bpm"),
            same_or_multiple(tracks, |t| t.field("bpm").unwrap_or_default()),
        ));
    }
    if tracks.iter().any(|t| !t.key.is_empty()) {
        out.push(PropRow::Field(
            t!("list.col_key"),
            same_or_multiple(tracks, |t| t.field("key").unwrap_or_default()),
        ));
    }
    out.push(PropRow::Group(t!("props.location")));
    // An audio CD track (Faz 39) is a drive and a track number, not a file.
    let cd = |t: &TrackInfo| crate::cd::uri::parse(&t.path).filter(|_| t.is_cdda());
    out.push(PropRow::Field(
        t!("props.file_name"),
        same_or_multiple(tracks, |t| match cd(t) {
            Some(u) => format!("cdda://{}:/{}", u.drive, u.track),
            None => t.file_name().to_string(),
        }),
    ));
    out.push(PropRow::Field(
        t!("props.folder"),
        same_or_multiple(tracks, |t| match cd(t) {
            Some(u) => format!("{}:", u.drive),
            None => t.folder().to_string(),
        }),
    ));
    let size: u64 = tracks.iter().map(|t| t.size).sum();
    let count_suffix = if multi {
        format!(" ({})", tn!("common.tracks", tracks.len()))
    } else {
        String::new()
    };
    out.push(PropRow::Field(
        t!("props.file_size"),
        if size > 0 {
            format!("{}{count_suffix}", format_size(size))
        } else {
            String::new()
        },
    ));
    out.push(PropRow::Group(t!("props.general")));
    let dur: u64 = tracks.iter().map(|t| t.duration_ms).sum();
    out.push(PropRow::Field(
        t!("props.duration"),
        format!("{}{count_suffix}", format_duration(dur)),
    ));
    out.push(PropRow::Field(
        t!("props.sample_rate"),
        same_or_multiple(tracks, |t| {
            if t.samplerate > 0 {
                format!("{} Hz", t.samplerate)
            } else {
                String::new()
            }
        }),
    ));
    out.push(PropRow::Field(
        t!("props.channels"),
        same_or_multiple(tracks, |t| num(t.channels as u32)),
    ));
    out.push(PropRow::Field(
        t!("props.bits_per_sample"),
        same_or_multiple(tracks, |t| {
            if t.bits == 0 || !t.lossless {
                "\u{2014}".to_string()
            } else {
                t.bits.to_string()
            }
        }),
    ));
    out.push(PropRow::Field(
        t!("props.bitrate"),
        same_or_multiple(tracks, |t| {
            if t.bitrate > 0 {
                format!("{} kbps", t.bitrate)
            } else {
                String::new()
            }
        }),
    ));
    out.push(PropRow::Field(
        t!("props.codec"),
        same_or_multiple(tracks, |t| t.codec.clone()),
    ));
    out.push(PropRow::Field(
        t!("props.encoding"),
        same_or_multiple(tracks, |t| {
            if t.codec.is_empty() {
                String::new()
            } else if t.lossless {
                t!("props.lossless").to_string()
            } else {
                t!("props.lossy").to_string()
            }
        }),
    ));
    out
}

/// Width of the name column: the widest field name plus padding, at least
/// [`NAME_COL`] and at most 45 % of the panel (Faz 50: names such as "Bits per
/// sample" and "Örnek başına bit" were cut at 88). `measure` gives a text's
/// width in pixels.
pub fn name_width(
    rows: &[PropRow],
    inner_w: i32,
    scale: f32,
    measure: &dyn Fn(&str) -> i32,
) -> i32 {
    let pad = px(6, scale);
    let min = px(NAME_COL, scale);
    let widest = rows
        .iter()
        .filter_map(|r| match r {
            PropRow::Field(n, _) => Some(measure(n)),
            PropRow::Group(_) => None,
        })
        .max()
        .unwrap_or(0);
    (widest + 2 * pad).clamp(min, (inner_w * 45 / 100).max(min))
}

pub fn draw(cx: &Ctx, r: Rect, rows: &[PropRow], scroll: i32) {
    let t = cx.t;
    cx.c.fill(r, t.surface);
    cx.c.frame(r, t.line, 1);
    let inner = r.inset_all(1);
    if inner.is_empty() {
        return;
    }
    let pad = cx.px(6);
    let name_w = name_width(rows, inner.w, cx.s, &|s| cx.measure(s, W_REGULAR));
    let header = Rect::new(inner.x, inner.y, inner.w, cx.px(HEADER_H).min(inner.h));
    cx.c.fill(header, t.header_bg);
    cx.c.hline(header.x, header.bottom() - 1, header.w, t.line_header);
    let hdr_text = Rect::new(header.x + pad, header.y, name_w - 2 * pad, header.h - 1);
    cx.text(t!("props.name"), hdr_text, t.text_header);
    cx.c.vline(header.x + name_w - 1, header.y, header.h - 1, t.line_header);
    let val_text = Rect::new(
        header.x + name_w + pad,
        header.y,
        (header.w - name_w - 2 * pad).max(0),
        header.h - 1,
    );
    cx.text(t!("props.value"), val_text, t.text_header);
    let body = Rect::new(
        inner.x,
        header.bottom(),
        inner.w,
        (inner.bottom() - header.bottom()).max(0),
    );
    if rows.is_empty() {
        let hint = Rect::new(
            body.x + pad,
            body.y + cx.px(8),
            (body.w - 2 * pad).max(0),
            cx.px(16),
        );
        cx.text(t!("props.no_selection"), hint, t.text_secondary);
        return;
    }
    let row_h = cx.px(ROW_H);
    cx.c.push_clip(body);
    let mut y = body.y - scroll;
    for row in rows {
        if y >= body.bottom() {
            break;
        }
        if y + row_h > body.y {
            match row {
                PropRow::Group(name) => {
                    let gr = Rect::new(body.x, y, body.w, row_h);
                    cx.c.fill(gr, t.group_bg);
                    cx.c.hline(gr.x, gr.bottom() - 1, gr.w, t.line_soft);
                    let tr = Rect::new(gr.x + pad, gr.y, (gr.w - 2 * pad).max(0), row_h - 1);
                    cx.c.text(name, tr, &cx.style_w(t.text, W_SEMIBOLD));
                }
                PropRow::Field(name, value) => {
                    let nr = Rect::new(body.x + pad, y, (name_w - 2 * pad).max(0), row_h);
                    cx.text(name, nr, t.text_secondary);
                    let vr = Rect::new(
                        body.x + name_w + pad,
                        y,
                        (body.w - name_w - 2 * pad).max(0),
                        row_h,
                    );
                    cx.text(value, vr, t.text);
                }
            }
        }
        y += row_h;
    }
    cx.c.pop_clip();
}

/// The whole text of the name or value at (`x`, `y`) of the panel [`draw`]
/// paints in `r`, when it is wider than its column and drawn with an ellipsis
/// (§18: fixed-width fields get an ellipsis and a tooltip); `None` elsewhere.
/// `measure` gives a text's width in pixels at `scale`.
pub fn clipped_text_at(
    r: Rect,
    rows: &[PropRow],
    scroll: i32,
    scale: f32,
    (x, y): (i32, i32),
    measure: &dyn Fn(&str) -> i32,
) -> Option<String> {
    let inner = r.inset_all(1);
    let header_h = px(HEADER_H, scale).min(inner.h);
    let body = Rect::new(
        inner.x,
        inner.y + header_h,
        inner.w,
        (inner.h - header_h).max(0),
    );
    if !body.contains(x, y) {
        return None;
    }
    let row_h = px(ROW_H, scale).max(1);
    let i = usize::try_from((y - body.y + scroll) / row_h).ok()?;
    let PropRow::Field(name, value) = rows.get(i)? else {
        return None;
    };
    let (pad, name_w) = (px(6, scale), name_width(rows, inner.w, scale, measure));
    let (text, w) = if x < body.x + name_w {
        (*name, name_w - 2 * pad)
    } else {
        (value.as_str(), body.w - name_w - 2 * pad)
    };
    (!text.is_empty() && measure(text) > w).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_and_multi() {
        let a = TrackInfo {
            artist: "A".into(),
            title: "One".into(),
            duration_ms: 60_000,
            size: 1000,
            codec: "MP3".into(),
            bits: 0,
            ..Default::default()
        };
        let b = TrackInfo {
            artist: "A".into(),
            title: "Two".into(),
            duration_ms: 90_000,
            size: 1000,
            codec: "MP3".into(),
            ..Default::default()
        };
        let r = rows(&[&a]);
        assert!(r.contains(&PropRow::Field("Title", "One".into())));
        assert!(r.contains(&PropRow::Field("Bits per sample", "\u{2014}".into())));
        let r = rows(&[&a, &b]);
        assert!(r.contains(&PropRow::Field("Artist", "A".into())));
        assert!(r.contains(&PropRow::Field("Title", MULTIPLE.into())));
        assert!(r.contains(&PropRow::Field("Duration", "2:30 (2 tracks)".into())));
        assert!(rows(&[]).is_empty());
    }
}

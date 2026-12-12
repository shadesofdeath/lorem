//! Properties panel of layout A (§7.4): Name/Value table of the selection.

use crate::geom::Rect;
use crate::library::track::{format_duration, TrackInfo};
use crate::ui::draw::{Ctx, W_SEMIBOLD};
use crate::ui::fmt::format_size;

type FieldFn<'f> = &'f dyn Fn(&TrackInfo) -> String;

pub const MULTIPLE: &str = "\u{00AB}multiple values\u{00BB}";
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
            return MULTIPLE.to_string();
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
    let mut out = vec![PropRow::Group("Metadata")];
    let fields: [(&'static str, FieldFn); 7] = [
        ("Artist", &|t| t.artist.clone()),
        ("Title", &|t| t.display_title()),
        ("Album", &|t| t.album.clone()),
        ("Date", &|t| t.date.clone()),
        ("Genre", &|t| t.genre.clone()),
        ("Track number", &|t| num(t.track_no)),
        ("Total tracks", &|t| num(t.track_total)),
    ];
    for (name, f) in fields {
        out.push(PropRow::Field(name, same_or_multiple(tracks, f)));
    }
    out.push(PropRow::Group("Location"));
    out.push(PropRow::Field(
        "File name",
        same_or_multiple(tracks, |t| t.file_name().to_string()),
    ));
    out.push(PropRow::Field(
        "Folder",
        same_or_multiple(tracks, |t| t.folder().to_string()),
    ));
    let size: u64 = tracks.iter().map(|t| t.size).sum();
    let count_suffix = if multi {
        format!(" ({} tracks)", tracks.len())
    } else {
        String::new()
    };
    out.push(PropRow::Field(
        "File size",
        if size > 0 {
            format!("{}{count_suffix}", format_size(size))
        } else {
            String::new()
        },
    ));
    out.push(PropRow::Group("General"));
    let dur: u64 = tracks.iter().map(|t| t.duration_ms).sum();
    out.push(PropRow::Field(
        "Duration",
        format!("{}{count_suffix}", format_duration(dur)),
    ));
    out.push(PropRow::Field(
        "Sample rate",
        same_or_multiple(tracks, |t| {
            if t.samplerate > 0 {
                format!("{} Hz", t.samplerate)
            } else {
                String::new()
            }
        }),
    ));
    out.push(PropRow::Field(
        "Channels",
        same_or_multiple(tracks, |t| num(t.channels as u32)),
    ));
    out.push(PropRow::Field(
        "Bits per sample",
        same_or_multiple(tracks, |t| {
            if t.bits == 0 || !t.lossless {
                "\u{2014}".to_string()
            } else {
                t.bits.to_string()
            }
        }),
    ));
    out.push(PropRow::Field(
        "Bitrate",
        same_or_multiple(tracks, |t| {
            if t.bitrate > 0 {
                format!("{} kbps", t.bitrate)
            } else {
                String::new()
            }
        }),
    ));
    out.push(PropRow::Field(
        "Codec",
        same_or_multiple(tracks, |t| t.codec.clone()),
    ));
    out.push(PropRow::Field(
        "Encoding",
        same_or_multiple(tracks, |t| {
            if t.codec.is_empty() {
                String::new()
            } else if t.lossless {
                "lossless".to_string()
            } else {
                "lossy".to_string()
            }
        }),
    ));
    out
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
    let name_w = cx.px(NAME_COL);
    let header = Rect::new(inner.x, inner.y, inner.w, cx.px(HEADER_H).min(inner.h));
    cx.c.fill(header, t.header_bg);
    cx.c.hline(header.x, header.bottom() - 1, header.w, t.line_header);
    let hdr_text = Rect::new(header.x + pad, header.y, name_w - 2 * pad, header.h - 1);
    cx.text("Name", hdr_text, t.text_header);
    cx.c.vline(header.x + name_w - 1, header.y, header.h - 1, t.line_header);
    let val_text = Rect::new(
        header.x + name_w + pad,
        header.y,
        (header.w - name_w - 2 * pad).max(0),
        header.h - 1,
    );
    cx.text("Value", val_text, t.text_header);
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
        cx.text("No items selected", hint, t.text_secondary);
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

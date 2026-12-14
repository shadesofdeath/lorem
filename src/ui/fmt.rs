//! Text shown in the chrome: window title, status bar, group headers (§6.3).

use crate::app::model::{Model, PlayStatus};
use crate::library::track::{format_duration, TrackInfo};

/// Group header text for a track using the group format string.
pub fn group_title(fmt: &str, t: &TrackInfo) -> String {
    crate::playlist::titleformat::format(fmt, &TrackFields(t))
}

/// Adapter exposing track fields to the format engine.
pub struct TrackFields<'a>(pub &'a TrackInfo);

impl crate::playlist::titleformat::FieldSource for TrackFields<'_> {
    fn field(&self, name: &str) -> Option<String> {
        self.0.field(name)
    }
}

/// `Artist – Title` (U+2013), or the stream title / station name for radio.
pub fn artist_title(m: &Model) -> Option<String> {
    let n = m.now.as_ref()?;
    if n.info.is_stream() {
        return Some(match &n.stream_title {
            Some(s) if !s.is_empty() => s.clone(),
            _ => n.info.display_title(),
        });
    }
    let artist = n.info.artist.as_str();
    let title = n.info.display_title();
    Some(if artist.is_empty() {
        title
    } else {
        format!("{artist} \u{2013} {title}")
    })
}

/// Window title (§6.3): `Artist – Title — Lorem`, `(paused)` while paused.
pub fn window_title(m: &Model) -> String {
    match (m.status, artist_title(m)) {
        (PlayStatus::Playing, Some(at)) => format!("{at} \u{2014} Lorem"),
        (PlayStatus::Paused, Some(at)) => {
            format!("{at} {} \u{2014} Lorem", crate::t!("status.paused"))
        }
        _ => "Lorem".to_string(),
    }
}

/// Left status bar text (§6.3). The fields and their format are the same in
/// every language (§18); only "Stopped." and "(paused)" are translated.
pub fn status_left(m: &Model) -> String {
    let n = match (&m.now, m.status) {
        (Some(n), PlayStatus::Playing | PlayStatus::Paused) => n,
        _ => return crate::t!("status.stopped").to_string(),
    };
    let t = &n.info;
    let mut parts: Vec<String> = Vec::new();
    if !t.codec.is_empty() {
        parts.push(t.codec.clone());
    }
    if t.bitrate > 0 {
        parts.push(format!("{} kbps", t.bitrate));
    }
    if t.samplerate > 0 {
        parts.push(format!("{} Hz", t.samplerate));
    }
    if t.channels > 0 {
        parts.push(t.channels_label().to_string());
    }
    let pos = format_duration(n.position_ms);
    if t.is_stream() || n.duration_ms == 0 {
        parts.push(pos);
    } else {
        parts.push(format!("{pos} / {}", format_duration(n.duration_ms)));
    }
    if let Some(i) = m.chapter_at() {
        parts.push(crate::t!(
            "status.chapter",
            n = i + 1,
            count = m.chapters().len()
        ));
    }
    let mut s = parts.join(" | ");
    if m.status == PlayStatus::Paused {
        s.push(' ');
        s.push_str(crate::t!("status.paused"));
    }
    if (m.speed - 1.0).abs() > 0.001 {
        s.push_str(&format!(" | {:.2}\u{00D7}", m.speed));
    }
    // Faz 43: a running A-B loop, intro scan.
    for mark in crate::app::playmodes::status_marks(m) {
        s.push_str(" | ");
        s.push_str(mark);
    }
    s
}

/// Right status bar text: `46 tracks | 3:37:23` for the active playlist.
pub fn status_right(m: &Model) -> String {
    let Some(p) = m.active_playlist() else {
        return String::new();
    };
    let n = p.len();
    format!(
        "{} | {}",
        crate::tn!("status.tracks", n, count = format_count(n as u64)),
        format_duration(m.playlist_duration(p))
    )
}

/// 150000 → "150,000".
pub fn format_count(n: u64) -> String {
    crate::util::text::format_thousands(n)
}

/// File size like `42.4 MB`.
pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b >= KB * KB * KB {
        format!("{:.2} GB", b / (KB * KB * KB))
    } else if b >= KB * KB {
        format!("{:.1} MB", b / (KB * KB))
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_texts() {
        let m = Model::demo(PlayStatus::Playing);
        assert_eq!(
            window_title(&m),
            "Northern Static \u{2013} Harbour Lights \u{2014} Lorem"
        );
        assert_eq!(
            status_left(&m),
            "FLAC | 1411 kbps | 44100 Hz | stereo | 1:23 / 4:56"
        );
        assert_eq!(status_right(&m), "46 tracks | 3:37:23");
        let p = Model::demo(PlayStatus::Paused);
        assert!(status_left(&p).ends_with("1:23 / 4:56 (paused)"));
        assert_eq!(
            window_title(&p),
            "Northern Static \u{2013} Harbour Lights (paused) \u{2014} Lorem"
        );
        let s = Model::demo(PlayStatus::Stopped);
        assert_eq!(status_left(&s), "Stopped.");
        assert_eq!(window_title(&s), "Lorem");
        assert_eq!(format_count(150000), "150,000");
        assert_eq!(format_count(999), "999");
    }

    /// Faz 43: the A-B loop and intro scan show at the end while they run.
    #[test]
    fn playback_modes_in_the_status_bar() {
        let mut m = Model::demo(PlayStatus::Paused);
        m.extras.ab = Some(crate::app::playmodes::AbLoop {
            play: m.starts,
            a_ms: 60_000,
            b_ms: Some(90_000),
        });
        m.extras.intro_scan = true;
        m.speed = 1.5;
        assert!(
            status_left(&m).ends_with("1:23 / 4:56 (paused) | 1.50\u{00D7} | A-B | Intro scan"),
            "{}",
            status_left(&m)
        );
        crate::app::playmodes::clear_ab(&mut m);
        assert!(status_left(&m).ends_with("\u{00D7} | Intro scan"));
        crate::app::playback::stop(&mut m);
        assert_eq!(status_left(&m), "Stopped.");
    }
}

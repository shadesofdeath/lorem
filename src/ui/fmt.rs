//! Text shown in the chrome: window title, status bar, group headers (§6.3).
//! The window title and the status bar follow the format strings of
//! [`super::formats`] (Faz 36).

use super::formats::{Fields, FormatKind};
use crate::app::model::{Model, PlayStatus};
use crate::library::track::TrackInfo;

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

/// A track is playing or paused: the formats apply (else the fixed texts).
pub fn is_active(m: &Model) -> bool {
    m.now.is_some() && m.status != PlayStatus::Stopped
}

/// Window title (§6.3): `Artist – Title — Lorem`, `(paused)` while paused
/// (`display.window_title`); `Lorem` when stopped or when the format gives
/// nothing.
pub fn window_title(m: &Model) -> String {
    if !is_active(m) {
        return "Lorem".to_string();
    }
    let title = m.formats.eval(FormatKind::WindowTitle, &Fields::of(m));
    if title.trim().is_empty() {
        "Lorem".to_string()
    } else {
        title
    }
}

/// Left status bar text (§6.3, `display.status_bar`): `FLAC | 1411 kbps |
/// 44100 Hz | stereo | 1:23 / 4:56` by default. The fields and their format
/// are the same in every language (§18); only "Stopped." and "(paused)" are
/// translated. A running A-B loop or intro scan (Faz 43) follows whatever the
/// format gives.
pub fn status_left(m: &Model) -> String {
    if !is_active(m) {
        return crate::t!("status.stopped").to_string();
    }
    let mut s = m.formats.eval(FormatKind::StatusBar, &Fields::of(m));
    for mark in crate::app::playmodes::status_marks(m) {
        if !s.is_empty() {
            s.push_str(" | ");
        }
        s.push_str(mark);
    }
    s
}

/// Right status bar text (`display.status_bar_right`): `46 tracks | 3:37:23`
/// for the active playlist by default.
pub fn status_right(m: &Model) -> String {
    m.formats.eval(FormatKind::StatusBarRight, &Fields::of(m))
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

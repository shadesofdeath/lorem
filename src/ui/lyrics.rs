//! Lyrics panel (§13.4): what it shows, which line is active, how far it is
//! scrolled, and its drawing — shared by layout B's right pane and layout A's
//! Lyrics window. Pure state; the controller feeds it positions and clicks.
//!
//! Every lyric line is one 22 px row (empty lines stay as blank rows); a line
//! wider than the panel is trimmed with an ellipsis. Synced lyrics keep the
//! active line at a third of the panel height, jumping without animation when
//! it changes; a wheel scroll holds that for five seconds. Plain lyrics only
//! scroll by hand.

use crate::geom::{px, Rect};
use crate::lyrics::lrc::{self, Lyrics};
use crate::sys::d2d::{Align, Font, TextStyle};
use crate::ui::draw::{Ctx, W_REGULAR, W_SEMIBOLD};
use std::path::PathBuf;

/// Row height of a lyric line (96-DPI px).
pub const ROW_H: i32 = 22;
/// How long a wheel scroll suspends the automatic scrolling.
pub const HOLD_MS: u64 = 5000;
/// Offset step of the context menu (§13.4).
pub const OFFSET_STEP_MS: i32 = 500;

/// What the panel shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Content {
    /// No track: nothing.
    #[default]
    Empty,
    /// The lookup is running (`Searching…`).
    Searching,
    /// `No lyrics for this track`.
    NotFound,
    /// LRCLIB marks the track instrumental.
    Instrumental,
    /// [`LyricsPanel::lyrics`].
    Text,
}

/// Lyrics text size (Preferences › Display, panel menu).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FontSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl FontSize {
    /// Text size in 96-DPI px (§7.2: 12 / 13 / 15).
    pub fn px(self) -> i32 {
        match self {
            FontSize::Small => 12,
            FontSize::Medium => 13,
            FontSize::Large => 15,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LyricsPanel {
    /// Track shown (0: none).
    pub track: u32,
    /// The track's `lyrics_cache` / `lyrics_offsets` key.
    pub key: String,
    pub content: Content,
    pub lyrics: Lyrics,
    /// The text as found (LRC when synced): Copy, Edit lyrics, Save as .lrc.
    pub text: String,
    /// Header label (`synced · LRCLIB`).
    pub label: String,
    /// User offset of this track (ms; positive = lyrics earlier).
    pub offset_ms: i32,
    /// Scroll position in device px.
    pub scroll: i32,
    /// Clock ms until which a wheel scroll holds the automatic scrolling.
    pub hold_until: u64,
    pub active: Option<usize>,
    pub word: Option<usize>,
    pub font: FontSize,
    pub center: bool,
    /// The file the lyrics were read from (embedded and local sources).
    pub source_path: Option<PathBuf>,
    /// Where the shown lyrics came from (`None`: nothing found).
    pub source: Option<crate::lyrics::resolve::Source>,
}

impl LyricsPanel {
    /// Synced lyrics on screen (line times, click to seek, highlight).
    pub fn synced(&self) -> bool {
        self.content == Content::Text && self.lyrics.synced
    }

    /// `[offset:]` of the lyrics plus the user offset.
    pub fn total_offset(&self) -> i32 {
        self.lyrics.meta.offset_ms.saturating_add(self.offset_ms)
    }

    /// A new track: `Searching…` until its lyrics arrive (`track` 0: nothing).
    pub fn start(&mut self, track: u32, key: String) {
        let (font, center) = (self.font, self.center);
        *self = LyricsPanel {
            track,
            key,
            content: if track == 0 {
                Content::Empty
            } else {
                Content::Searching
            },
            font,
            center,
            ..LyricsPanel::default()
        };
    }

    /// The lookup's answer for the shown track.
    pub fn show(
        &mut self,
        outcome: &crate::lyrics::resolve::Outcome,
        label: String,
        offset_ms: i32,
    ) {
        use crate::lyrics::resolve::Outcome;
        self.label = label;
        self.offset_ms = offset_ms;
        self.scroll = 0;
        self.hold_until = 0;
        self.active = None;
        self.word = None;
        match outcome {
            Outcome::Found(f) => {
                self.content = Content::Text;
                self.lyrics = f.lyrics.clone();
                self.text = f.text.clone();
                self.source_path = f.path.clone();
                self.source = Some(f.source);
            }
            Outcome::Instrumental(s) => {
                self.content = Content::Instrumental;
                self.lyrics = Lyrics::default();
                self.text.clear();
                self.source_path = None;
                self.source = Some(*s);
            }
            Outcome::NotFound => {
                self.content = Content::NotFound;
                self.lyrics = Lyrics::default();
                self.text.clear();
                self.source_path = None;
                self.source = None;
            }
        }
    }

    pub fn row_h(scale: f32) -> i32 {
        px(ROW_H, scale)
    }

    /// Height of all lines in device px.
    pub fn content_h(&self, scale: f32) -> i32 {
        if self.content != Content::Text {
            return 0;
        }
        (self.lyrics.lines.len() as i32).saturating_mul(Self::row_h(scale))
    }

    /// The scroll position that puts the active line at a third of `view_h`.
    pub fn auto_scroll(&self, view_h: i32, scale: f32) -> i32 {
        let Some(i) = self.active else {
            return 0;
        };
        let row = Self::row_h(scale);
        let y = i as i32 * row;
        let max = (self.content_h(scale) - row).max(0);
        (y + row / 2 - view_h / 3).clamp(0, max)
    }

    /// Follows playback position `pos_ms` at clock time `now`: active line and
    /// word, and (unless held by a wheel scroll) the scroll position. `true` when
    /// something on screen changed.
    pub fn update(&mut self, pos_ms: u64, now: u64, view_h: i32, scale: f32) -> bool {
        if !self.synced() {
            return false;
        }
        let pos = u32::try_from(pos_ms).unwrap_or(u32::MAX);
        let off = self.total_offset();
        let active = lrc::active_line(&self.lyrics.lines, pos, off);
        let word = active
            .and_then(|i| self.lyrics.lines.get(i))
            .and_then(|l| lrc::active_word(l, pos, off));
        let mut changed = active != self.active || word != self.word;
        self.active = active;
        self.word = word;
        if now >= self.hold_until {
            let s = self.auto_scroll(view_h, scale);
            changed |= s != self.scroll;
            self.scroll = s;
        }
        changed
    }

    /// Milliseconds of playback until the active line or word next changes.
    pub fn next_change_ms(&self, pos_ms: u64) -> Option<u64> {
        if !self.synced() {
            return None;
        }
        let target = i64::try_from(pos_ms).unwrap_or(i64::MAX) + i64::from(self.total_offset());
        let mut best: Option<i64> = None;
        let mut consider = |t: u32| {
            let t = i64::from(t);
            if t > target && best.is_none_or(|b| t < b) {
                best = Some(t);
            }
        };
        for line in &self.lyrics.lines {
            if let Some(t) = line.time_ms {
                consider(t);
            }
        }
        if let Some(line) = self.active.and_then(|i| self.lyrics.lines.get(i)) {
            for w in &line.words {
                consider(w.time_ms);
            }
        }
        best.map(|t| (t - target) as u64)
    }

    /// Line at `y` px below the top of the text area.
    pub fn line_at(&self, y: i32, scale: f32) -> Option<usize> {
        if self.content != Content::Text || y < 0 {
            return None;
        }
        let i = ((y + self.scroll) / Self::row_h(scale)) as usize;
        (i < self.lyrics.lines.len()).then_some(i)
    }

    /// Time to seek to when line `i` is clicked (synced lyrics only), with the
    /// offset taken back out.
    pub fn seek_ms(&self, i: usize) -> Option<u64> {
        if !self.synced() {
            return None;
        }
        let t = i64::from(self.lyrics.lines.get(i)?.time_ms?) - i64::from(self.total_offset());
        Some(t.max(0) as u64)
    }

    /// Wheel scroll by `dy` device px (positive = down): holds the automatic
    /// scrolling.
    pub fn wheel(&mut self, dy: i32, now: u64, view_h: i32, scale: f32) -> bool {
        if self.content != Content::Text {
            return false;
        }
        let max = (self.content_h(scale) - view_h).max(0).max(self.scroll);
        let s = (self.scroll + dy).clamp(0, max);
        self.hold_until = now + HOLD_MS;
        let changed = s != self.scroll;
        self.scroll = s;
        changed
    }

    /// Keeps the scroll position valid after a resize.
    pub fn resized(&mut self, view_h: i32, scale: f32) {
        if self.synced() {
            self.scroll = self.auto_scroll(view_h, scale);
        } else {
            let max = (self.content_h(scale) - view_h).max(0);
            self.scroll = self.scroll.clamp(0, max);
        }
    }

    /// Text for Copy: the lines without times.
    pub fn plain_text(&self) -> String {
        self.lyrics
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\r\n")
    }
}

/// The header label in the interface language (§18). The lookup labels the
/// source in English (`synced · LRCLIB`, `embedded`, `cache`, `.lrc`); the
/// words are translated here, at paint time, so a language change shows at
/// once; file extensions and LRCLIB stay as they are.
pub fn label_text(label: &str) -> String {
    let (synced, source) = match label.strip_prefix("synced \u{00B7} ") {
        Some(rest) => (true, rest),
        None => (false, label),
    };
    let source = match source {
        "embedded" => crate::t!("lyrics.embedded"),
        "cache" => crate::t!("lyrics.cache"),
        other => other,
    };
    if synced {
        format!("{} \u{00B7} {source}", crate::t!("lyrics.synced"))
    } else {
        source.to_string()
    }
}

/// Draws the panel body into `view` (the text area inside the padding).
pub fn paint(cx: &Ctx, view: Rect, p: &LyricsPanel) {
    let t = cx.t;
    let center = |s: &str| {
        cx.c.text(s, view, &cx.style(t.text_secondary).align(Align::Center));
    };
    match p.content {
        Content::Empty => {}
        Content::Searching => center(crate::t!("common.searching")),
        Content::NotFound => center(crate::t!("lyrics.none")),
        Content::Instrumental => center(crate::t!("lyrics.instrumental")),
        Content::Text => {
            if p.lyrics.lines.is_empty() {
                center(crate::t!("lyrics.none"));
                return;
            }
            let row = LyricsPanel::row_h(cx.s);
            let size = p.font.px() as f32 * cx.s;
            let align = if p.center { Align::Center } else { Align::Left };
            let synced = p.synced();
            cx.c.push_clip(view);
            let first = (p.scroll / row.max(1)).max(0) as usize;
            for (i, line) in p.lyrics.lines.iter().enumerate().skip(first) {
                let y = view.y + i as i32 * row - p.scroll;
                if y >= view.bottom() {
                    break;
                }
                if line.text.trim().is_empty() {
                    continue;
                }
                let r = Rect::new(view.x, y, view.w, row);
                let active = synced && p.active == Some(i);
                let weight = if active { W_SEMIBOLD } else { W_REGULAR };
                let color = match (synced, active) {
                    (false, _) => t.text,
                    (true, true) => t.accent,
                    (true, false) => t.text_secondary,
                };
                // A line cut by the panel's edge fades with the part that shows,
                // so the edge reads as a fade rather than half a line (Faz 50);
                // it scrolls in and out smoothly, without popping.
                let shown = (r.bottom().min(view.bottom()) - r.y.max(view.y)).max(0);
                let color = if shown < row {
                    color.mix(t.surface, 0.45 * shown as f32 / row as f32)
                } else {
                    color
                };
                let font = Font::new(size, weight).with_role(crate::sys::fonts::FontRole::Lyrics);
                let style = TextStyle::new(font, color).align(align);
                match (active, p.word.and_then(|w| line.words.get(w))) {
                    (true, Some(w)) => {
                        // Enhanced LRC: the words sung so far in the accent colour.
                        let sung = utf16_len(&line.text[..w.end.min(line.text.len())]);
                        let all = utf16_len(&line.text);
                        let style = TextStyle {
                            color: t.text,
                            ..style
                        };
                        cx.c.text_runs(
                            &line.text,
                            r,
                            &style,
                            &[(0, sung, t.accent), (sung, all - sung, t.text)],
                        );
                    }
                    _ => cx.c.text(&line.text, r, &style),
                }
            }
            cx.c.pop_clip();
        }
    }
}

fn utf16_len(s: &str) -> u32 {
    s.encode_utf16().count() as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::resolve::{Found, Outcome, Source};

    fn panel(text: &str) -> LyricsPanel {
        let mut p = LyricsPanel::default();
        p.start(7, "k".into());
        let lyrics = lrc::parse(text);
        let outcome = Outcome::Found(Found {
            source: Source::LrcFile,
            synced: lyrics.synced,
            lyrics,
            text: text.into(),
            path: None,
        });
        p.show(&outcome, outcome.label(), 0);
        p
    }

    const DEMO: &str = "[00:12.00]one\n[00:19.00]two\n[00:27.00]three\n[00:34.00]\n[00:52.00]five";

    #[test]
    fn active_line_follows_the_position_and_offset() {
        let mut p = panel(DEMO);
        assert_eq!(p.label, "synced · .lrc");
        assert!(!p.update(5_000, 0, 220, 1.0), "nothing active yet");
        assert_eq!(p.active, None);
        assert!(p.update(19_500, 0, 220, 1.0));
        assert_eq!(p.active, Some(1));
        p.offset_ms = 1000;
        p.update(18_000, 0, 220, 1.0);
        assert_eq!(p.active, Some(1), "offset: lyrics earlier");
        assert_eq!(
            p.next_change_ms(18_000),
            Some(8_000),
            "27 s line at 18 s + 1 s offset"
        );
        assert_eq!(p.seek_ms(2), Some(26_000));
    }

    #[test]
    fn auto_scroll_keeps_the_active_line_at_a_third_and_wheel_holds_it() {
        let mut p = panel(
            &(0..40)
                .map(|i| format!("[00:{i:02}.00]line {i}\n"))
                .collect::<String>(),
        );
        p.update(30_000, 0, 300, 1.0);
        assert_eq!(p.active, Some(30));
        assert_eq!(p.scroll, 30 * 22 + 11 - 100);
        assert_eq!(
            p.line_at(100, 1.0),
            Some(30),
            "the active line sits at a third"
        );
        // The wheel holds the automatic scrolling for five seconds.
        assert!(p.wheel(-3 * 22, 1_000, 300, 1.0));
        let held = p.scroll;
        p.update(31_000, 2_000, 300, 1.0);
        assert_eq!(p.scroll, held);
        p.update(31_000, 6_001, 300, 1.0);
        assert_eq!(p.scroll, 31 * 22 + 11 - 100);
        // At 2× everything doubles.
        p.update(31_000, 9_000, 600, 2.0);
        assert_eq!(p.scroll, (31 * 22 + 11 - 100) * 2);
    }

    #[test]
    fn plain_lyrics_scroll_by_hand_only() {
        let mut p = panel("first\nsecond\n\nfourth");
        assert!(!p.synced());
        assert_eq!(p.label, ".lrc");
        assert!(!p.update(10_000, 0, 30, 1.0));
        assert_eq!(p.seek_ms(0), None);
        assert!(p.wheel(22, 0, 30, 1.0));
        assert_eq!(p.scroll, 22);
        p.wheel(220, 0, 30, 1.0);
        assert_eq!(p.scroll, 4 * 22 - 30, "clamped to the end");
        assert_eq!(p.plain_text(), "first\r\nsecond\r\n\r\nfourth");
    }

    #[test]
    fn new_tracks_start_searching_and_keep_the_view_options() {
        let mut p = panel(DEMO);
        p.font = FontSize::Large;
        p.center = true;
        p.start(9, "x".into());
        assert_eq!(
            (p.content, p.font, p.center),
            (Content::Searching, FontSize::Large, true)
        );
        assert!(p.lyrics.lines.is_empty());
        p.start(0, String::new());
        assert_eq!(p.content, Content::Empty);
        p.show(&Outcome::Instrumental(Source::Lrclib), "LRCLIB".into(), 0);
        assert_eq!(p.content, Content::Instrumental);
    }
}

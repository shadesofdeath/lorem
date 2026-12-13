//! Player events: hooks start programs on them, plugin processes receive them
//! as `{"type":"event", …}` lines.

use std::collections::BTreeMap;

use serde_json::Value;

use super::fields::TrackFields;

/// What happened. The spellings are the hook `event` values and the
/// protocol's `"event"` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum EventKind {
    TrackStarted,
    TrackFinished,
    TrackSkipped,
    Paused,
    Resumed,
    Stopped,
    RatingChanged,
    LibraryUpdated,
    PlaylistChanged,
    /// Playback state and position (see [`Event::state`]); mainly for plugin
    /// processes, hooks may use it too.
    State,
}

impl EventKind {
    /// Every kind, in schema order.
    pub const ALL: [EventKind; 10] = [
        EventKind::TrackStarted,
        EventKind::TrackFinished,
        EventKind::TrackSkipped,
        EventKind::Paused,
        EventKind::Resumed,
        EventKind::Stopped,
        EventKind::RatingChanged,
        EventKind::LibraryUpdated,
        EventKind::PlaylistChanged,
        EventKind::State,
    ];

    /// The spelling in `config.toml` and in protocol messages.
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::TrackStarted => "track_started",
            EventKind::TrackFinished => "track_finished",
            EventKind::TrackSkipped => "track_skipped",
            EventKind::Paused => "paused",
            EventKind::Resumed => "resumed",
            EventKind::Stopped => "stopped",
            EventKind::RatingChanged => "rating_changed",
            EventKind::LibraryUpdated => "library_updated",
            EventKind::PlaylistChanged => "playlist_changed",
            EventKind::State => "state",
        }
    }

    /// Parses a spelling; surrounding spaces and ASCII case are ignored.
    pub fn parse(s: &str) -> Option<EventKind> {
        let s = s.trim();
        EventKind::ALL
            .into_iter()
            .find(|k| k.as_str().eq_ignore_ascii_case(s))
    }
}

impl std::fmt::Display for EventKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Playback state as plugins see it.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum PlayState {
    Playing,
    Paused,
    Stopped,
}

impl PlayState {
    /// `playing`, `paused` or `stopped`.
    pub fn as_str(self) -> &'static str {
        match self {
            PlayState::Playing => "playing",
            PlayState::Paused => "paused",
            PlayState::Stopped => "stopped",
        }
    }
}

/// One event: its kind, the track it concerns (empty when none) and
/// event-specific values (a rating, a position, a playlist name, …).
///
/// Hooks expand their arguments against `%event%` (the kind), then the track
/// fields, then `extra` (numbers and booleans as text). Plugin processes get
/// `{"type":"event","event":<kind>,"track":{…}}` with every `extra` entry as
/// a further top-level key (`type`, `event` and `track` are never overwritten).
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub kind: EventKind,
    pub fields: TrackFields,
    pub extra: BTreeMap<String, Value>,
}

impl Event {
    /// An event without a track or extra values.
    pub fn new(kind: EventKind) -> Event {
        Event {
            kind,
            fields: TrackFields::new(),
            extra: BTreeMap::new(),
        }
    }

    /// An event about a track.
    pub fn track(kind: EventKind, fields: TrackFields) -> Event {
        Event {
            kind,
            fields,
            extra: BTreeMap::new(),
        }
    }

    /// The `state` event: `{"type":"event","event":"state","state":"playing",
    /// "position_ms":…}`.
    pub fn state(state: PlayState, position_ms: u64) -> Event {
        Event::new(EventKind::State)
            .with("state", state.as_str())
            .with("position_ms", position_ms)
    }

    /// Adds (or replaces) an extra value.
    pub fn with(mut self, key: impl Into<String>, value: impl Into<Value>) -> Event {
        self.extra.insert(key.into(), value.into());
        self
    }
}

/// `extra` value as argument text: strings as they are, numbers and booleans
/// written out, `null` missing, arrays and objects as compact JSON.
pub(crate) fn value_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        other => Some(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip_their_spelling() {
        for kind in EventKind::ALL {
            assert_eq!(EventKind::parse(kind.as_str()), Some(kind));
            assert_eq!(kind.to_string(), kind.as_str());
        }
        assert_eq!(
            EventKind::parse(" Track_Started "),
            Some(EventKind::TrackStarted)
        );
        assert_eq!(EventKind::parse("track-started"), None);
        assert_eq!(EventKind::parse(""), None);
    }

    #[test]
    fn state_event_carries_state_and_position() {
        let e = Event::state(PlayState::Paused, 61_500);
        assert_eq!(e.kind, EventKind::State);
        assert!(e.fields.is_empty());
        assert_eq!(e.extra.get("state"), Some(&Value::from("paused")));
        assert_eq!(e.extra.get("position_ms"), Some(&Value::from(61_500u64)));
    }

    #[test]
    fn extra_values_as_argument_text() {
        assert_eq!(value_text(&Value::from("x y")), Some("x y".to_string()));
        assert_eq!(value_text(&Value::from(4)), Some("4".to_string()));
        assert_eq!(value_text(&Value::from(-2.5)), Some("-2.5".to_string()));
        assert_eq!(value_text(&Value::from(true)), Some("true".to_string()));
        assert_eq!(value_text(&Value::Null), None);
        assert_eq!(
            value_text(&serde_json::json!(["a", 1])),
            Some(r#"["a",1]"#.to_string())
        );
    }
}

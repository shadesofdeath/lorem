//! The JSON Lines protocol between Lorem and plugin processes, version 1.
//!
//! Every message is one JSON object on one line ending in `\n` (a `\r` before
//! it, surrounding spaces and a leading byte order mark are ignored; blank
//! lines are skipped). Lorem writes pure ASCII — other characters are escaped
//! as `\uXXXX` — so a plugin may read its input in any ASCII-compatible
//! encoding; plugin output is read as UTF-8 (invalid bytes become U+FFFD).
//!
//! Lorem → plugin (standard input):
//! - `{"type":"hello","protocol":1,"app":"Lorem","version":"0.1.0"}` first;
//! - `{"type":"event","event":"track_started","track":{"artist":…,"title":…}}`
//!   for every [`Event`]; event-specific values are further keys, e.g.
//!   `{"type":"event","event":"state","position_ms":1234,"state":"playing"}`
//!   or `{"type":"event","event":"rating_changed","track":{…},"rating":4}`;
//! - `{"type":"result","id":7,"ok":true,"data":…}` or
//!   `{"type":"result","id":7,"ok":false,"error":"…"}` for every command;
//! - `{"type":"bye"}` at shutdown, then standard input closes.
//!
//! Plugin → Lorem (standard output):
//! `{"type":"command","id":7,"command":"seek","args":{"position_ms":61000}}`.
//! `id` is a non-negative integer the result repeats; `args` may be left out
//! when a command takes none. Commands: `play`, `pause`, `playpause`, `stop`,
//! `next`, `previous`, `seek` {`position_ms`}, `set_volume` {`db`, clamped to
//! −60…0}, `enqueue` {`paths`: […]}, `rate` {`path`, `rating` 0–5}, `status`
//! {`text`}, `get_now_playing`, `get_state` (see [`Request`]). An unknown
//! command, bad arguments, invalid JSON or a line over [`MAX_LINE`] bytes get
//! an error result when an id can be found, and are only logged otherwise.
//! Standard error is logged line by line.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::mpsc::Receiver;
use std::sync::Arc;

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};

use super::event::{Event, PlayState};
use super::fields::TrackFields;
use crate::config::settings::limits::VOLUME_DB;

/// Protocol version in `hello`.
pub const PROTOCOL: u32 = 1;
/// The longest line read from a plugin, without its line break.
pub const MAX_LINE: usize = 1024 * 1024;
/// The longest `status` text, in characters.
pub const MAX_STATUS_CHARS: usize = 256;
/// The most `paths` of one `enqueue`.
pub const MAX_ENQUEUE: usize = 10_000;
/// Bytes kept from a line that is too long, to look for its id.
const ID_PREFIX: usize = 4096;
/// A line buffer that grew beyond this is given back after use.
const KEEP_BUFFER: usize = 64 * 1024;

/// What a plugin asks for, with typed arguments.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Previous,
    /// Jump to a position of the playing track.
    Seek {
        position_ms: u64,
    },
    /// Volume in dB, already clamped to the volume range (−60 … 0).
    SetVolume {
        db: f32,
    },
    /// Files or stream addresses to enqueue (like the `/enqueue` switch);
    /// 1 to [`MAX_ENQUEUE`] non-empty paths.
    Enqueue {
        paths: Vec<String>,
    },
    /// Rates the track at `path`: 1–5 stars, 0 removes the rating.
    Rate {
        path: String,
        rating: u8,
    },
    /// A status bar message: one line (control characters replaced by
    /// spaces, trimmed), at most [`MAX_STATUS_CHARS`] characters.
    Status {
        text: String,
    },
    /// Answer with [`now_playing_data`].
    GetNowPlaying,
    /// Answer with [`state_data`].
    GetState,
}

impl Request {
    /// The protocol name of the command.
    pub fn name(&self) -> &'static str {
        match self {
            Request::Play => "play",
            Request::Pause => "pause",
            Request::PlayPause => "playpause",
            Request::Stop => "stop",
            Request::Next => "next",
            Request::Previous => "previous",
            Request::Seek { .. } => "seek",
            Request::SetVolume { .. } => "set_volume",
            Request::Enqueue { .. } => "enqueue",
            Request::Rate { .. } => "rate",
            Request::Status { .. } => "status",
            Request::GetNowPlaying => "get_now_playing",
            Request::GetState => "get_state",
        }
    }

    /// The command `name` with its `args`; the error is the text of the error
    /// result.
    pub fn parse(name: &str, args: &Map<String, Value>) -> Result<Request, String> {
        Ok(match name {
            "play" => Request::Play,
            "pause" => Request::Pause,
            "playpause" => Request::PlayPause,
            "stop" => Request::Stop,
            "next" => Request::Next,
            "previous" => Request::Previous,
            "get_now_playing" => Request::GetNowPlaying,
            "get_state" => Request::GetState,
            "seek" => {
                let ms = number(args, name, "position_ms")?;
                if ms < 0.0 {
                    return Err(format!("{name}: \"position_ms\" must not be negative"));
                }
                Request::Seek {
                    position_ms: ms.round() as u64,
                }
            }
            "set_volume" => {
                let db = number(args, name, "db")? as f32;
                Request::SetVolume {
                    db: db.clamp(VOLUME_DB.0, VOLUME_DB.1),
                }
            }
            "enqueue" => {
                let Some(list) = args.get("paths") else {
                    return Err(format!("{name}: missing \"paths\""));
                };
                let Value::Array(items) = list else {
                    return Err(format!("{name}: \"paths\" must be a list of text"));
                };
                if items.is_empty() {
                    return Err(format!("{name}: \"paths\" is empty"));
                }
                if items.len() > MAX_ENQUEUE {
                    return Err(format!("{name}: more than {MAX_ENQUEUE} paths"));
                }
                let mut paths = Vec::with_capacity(items.len());
                for item in items {
                    match item.as_str().map(str::trim) {
                        Some(p) if is_path(p) => paths.push(p.to_string()),
                        _ => return Err(format!("{name}: every path must be non-empty text")),
                    }
                }
                Request::Enqueue { paths }
            }
            "rate" => {
                let path = text(args, name, "path")?.trim();
                if !is_path(path) {
                    return Err(format!("{name}: \"path\" must be non-empty text"));
                }
                let rating = number(args, name, "rating")?;
                if rating.fract() != 0.0 || !(0.0..=5.0).contains(&rating) {
                    return Err(format!(
                        "{name}: \"rating\" must be a whole number from 0 to 5"
                    ));
                }
                Request::Rate {
                    path: path.to_string(),
                    rating: rating as u8,
                }
            }
            "status" => Request::Status {
                text: one_line(text(args, name, "text")?, MAX_STATUS_CHARS),
            },
            other => return Err(format!("unknown command \"{}\"", one_line(other, 64))),
        })
    }
}

/// A path argument: not blank, no NUL.
fn is_path(p: &str) -> bool {
    !p.is_empty() && !p.contains('\0')
}

/// A finite number argument.
fn number(args: &Map<String, Value>, command: &str, key: &str) -> Result<f64, String> {
    match args.get(key) {
        None | Some(Value::Null) => Err(format!("{command}: missing \"{key}\"")),
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| format!("{command}: \"{key}\" must be a number")),
    }
}

/// A text argument.
fn text<'a>(args: &'a Map<String, Value>, command: &str, key: &str) -> Result<&'a str, String> {
    match args.get(key) {
        None | Some(Value::Null) => Err(format!("{command}: missing \"{key}\"")),
        Some(v) => v
            .as_str()
            .ok_or_else(|| format!("{command}: \"{key}\" must be text")),
    }
}

/// One line of at most `max` characters: control characters become spaces,
/// the ends are trimmed.
pub(crate) fn one_line(s: &str, max: usize) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .chars()
        .take(max)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// A plugin line that is not a valid command; `message` is the error text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejected {
    /// The command's id when one was found: the error is sent as its result.
    pub id: Option<u64>,
    pub message: String,
}

/// Understands one line from a plugin (without its `\n`): `Ok(None)` for a
/// blank line, the id and request of a command, or why it is rejected.
pub fn parse_line(line: &[u8]) -> Result<Option<(u64, Request)>, Rejected> {
    let text = String::from_utf8_lossy(line);
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.is_empty() {
        return Ok(None);
    }
    let reject = |id: Option<u64>, message: String| Rejected { id, message };
    let value: Value = serde_json::from_str(text)
        .map_err(|e| reject(find_id(text.as_bytes()), format!("invalid JSON: {e}")))?;
    let Value::Object(obj) = value else {
        return Err(reject(None, "a message must be a JSON object".into()));
    };
    let id = obj.get("id").and_then(Value::as_u64);
    match obj.get("type").and_then(Value::as_str) {
        Some("command") => {}
        Some(other) => {
            return Err(reject(
                id,
                format!("unknown message type \"{}\"", one_line(other, 64)),
            ))
        }
        None => return Err(reject(id, "missing \"type\"".into())),
    }
    let Some(id) = id else {
        return Err(reject(
            None,
            "a command needs an \"id\" (a non-negative integer)".into(),
        ));
    };
    let Some(name) = obj.get("command").and_then(Value::as_str) else {
        return Err(reject(Some(id), "missing \"command\"".into()));
    };
    let empty = Map::new();
    let args = match obj.get("args") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(m)) => m,
        Some(_) => return Err(reject(Some(id), "\"args\" must be an object".into())),
    };
    Request::parse(name, args)
        .map(|r| Some((id, r)))
        .map_err(|message| reject(Some(id), message))
}

/// The top-level `"id"` of a JSON object, read from its start only (what
/// follows may be cut off or invalid); integers only.
pub(crate) fn find_id(text: &[u8]) -> Option<u64> {
    let mut p = Scan { s: text, i: 0 };
    p.space();
    if !p.eat(b'{') {
        return None;
    }
    loop {
        p.space();
        let key = p.string()?;
        p.space();
        if !p.eat(b':') {
            return None;
        }
        p.space();
        if key == b"id" {
            return p.integer();
        }
        p.skip_value()?;
        p.space();
        if !p.eat(b',') {
            return None;
        }
    }
}

/// A cursor over JSON bytes for [`find_id`].
struct Scan<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> Scan<'a> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.i += 1;
        }
    }

    fn eat(&mut self, b: u8) -> bool {
        let hit = self.peek() == Some(b);
        if hit {
            self.i += 1;
        }
        hit
    }

    /// A string here: its raw bytes between the quotes (escapes untouched).
    fn string(&mut self) -> Option<&'a [u8]> {
        if !self.eat(b'"') {
            return None;
        }
        let start = self.i;
        loop {
            match self.peek()? {
                b'"' => {
                    let raw = self.s.get(start..self.i)?;
                    self.i += 1;
                    return Some(raw);
                }
                b'\\' => self.i += 2,
                _ => self.i += 1,
            }
        }
    }

    fn integer(&mut self) -> Option<u64> {
        let start = self.i;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        if matches!(self.peek(), Some(b'.' | b'e' | b'E')) {
            return None;
        }
        std::str::from_utf8(self.s.get(start..self.i)?)
            .ok()?
            .parse()
            .ok()
    }

    /// Skips one value; `None` when the text ends inside it.
    fn skip_value(&mut self) -> Option<()> {
        match self.peek()? {
            b'"' => {
                self.string()?;
            }
            b'{' | b'[' => {
                let mut depth = 0usize;
                loop {
                    match self.peek()? {
                        b'"' => {
                            self.string()?;
                            continue;
                        }
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                self.i += 1;
                                return Some(());
                            }
                        }
                        _ => {}
                    }
                    self.i += 1;
                }
            }
            _ => loop {
                match self.peek()? {
                    b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n' => break,
                    _ => self.i += 1,
                }
            },
        }
        Some(())
    }
}

/// What [`read_line`] found.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Line {
    /// A line (without `\n`) is in the buffer; the last one may lack its `\n`.
    Complete,
    /// The line was longer than allowed; the buffer holds its first bytes.
    TooLong,
    /// The stream ended.
    Eof,
}

/// Reads one line into `buf` (cleared first). A line of more than `max`
/// bytes is consumed to its end without being kept: [`Line::TooLong`] with
/// its first `keep` bytes in `buf`.
pub fn read_line<R: BufRead>(
    r: &mut R,
    max: usize,
    keep: usize,
    buf: &mut Vec<u8>,
) -> io::Result<Line> {
    buf.clear();
    let mut total = 0usize;
    let mut too_long = false;
    loop {
        let chunk = match r.fill_buf() {
            Ok(chunk) => chunk,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if chunk.is_empty() {
            return Ok(match (too_long, total) {
                (true, _) => Line::TooLong,
                (false, 0) => Line::Eof,
                (false, _) => Line::Complete,
            });
        }
        let newline = chunk.iter().position(|&b| b == b'\n');
        let part = chunk.get(..newline.unwrap_or(chunk.len())).unwrap_or(chunk);
        if !too_long && total + part.len() > max {
            too_long = true;
            buf.truncate(keep);
        }
        if too_long {
            let room = keep.saturating_sub(buf.len());
            buf.extend_from_slice(part.get(..room.min(part.len())).unwrap_or_default());
        } else {
            buf.extend_from_slice(part);
        }
        total += part.len();
        let used = part.len() + usize::from(newline.is_some());
        r.consume(used);
        if newline.is_some() {
            return Ok(if too_long {
                Line::TooLong
            } else {
                Line::Complete
            });
        }
    }
}

/// Where [`read_messages`] puts what it reads.
pub(crate) trait Inbound {
    /// A valid command. Returning `false` stops forwarding: the rest of the
    /// stream is still read (so the plugin never blocks writing) but dropped.
    fn command(&mut self, id: u64, request: Request) -> bool;
    /// A line to answer with an error result.
    fn reject(&mut self, id: u64, message: String);
    /// A line that cannot be answered (no id was found).
    fn ignore(&mut self, message: String);
}

/// Reads plugin lines until the stream ends or fails.
pub(crate) fn read_messages<R: Read>(r: R, sink: &mut impl Inbound) {
    let mut reader = BufReader::with_capacity(KEEP_BUFFER, r);
    let mut buf = Vec::new();
    let mut forward = true;
    loop {
        match read_line(&mut reader, MAX_LINE, ID_PREFIX, &mut buf) {
            Ok(Line::Eof) | Err(_) => break,
            Ok(Line::TooLong) => {
                let message = format!("line longer than {MAX_LINE} bytes");
                match find_id(&buf) {
                    Some(id) => sink.reject(id, message),
                    None => sink.ignore(message),
                }
            }
            Ok(Line::Complete) => match parse_line(&buf) {
                Ok(None) => {}
                Ok(Some((id, request))) => {
                    if forward {
                        forward = sink.command(id, request);
                    }
                }
                Err(Rejected {
                    id: Some(id),
                    message,
                }) => sink.reject(id, message),
                Err(Rejected { id: None, message }) => sink.ignore(message),
            },
        }
        if buf.capacity() > KEEP_BUFFER {
            buf = Vec::new();
        }
    }
}

/// A message for the writer thread of a plugin.
pub(crate) enum Outbound {
    /// An encoded line (with its `\n`).
    Line(Arc<str>),
    /// Close the plugin's standard input.
    Close,
}

/// Writes queued lines until [`Outbound::Close`], the queue's end or a write
/// error; then drops `w`, which closes the plugin's standard input.
pub(crate) fn write_messages<W: Write>(mut w: W, rx: Receiver<Outbound>) {
    for msg in rx {
        match msg {
            Outbound::Line(line) => {
                if w.write_all(line.as_bytes())
                    .and_then(|()| w.flush())
                    .is_err()
                {
                    break;
                }
            }
            Outbound::Close => break,
        }
    }
}

/// `{"type":"hello",…}` line.
pub fn encode_hello() -> String {
    #[derive(Serialize)]
    struct Hello {
        r#type: &'static str,
        protocol: u32,
        app: &'static str,
        version: &'static str,
    }
    encode(&Hello {
        r#type: "hello",
        protocol: PROTOCOL,
        app: crate::build_info::NAME,
        version: crate::build_info::VERSION,
    })
}

/// `{"type":"event",…}` line.
pub fn encode_event(event: &Event) -> String {
    #[derive(Serialize)]
    struct EventMsg<'a> {
        r#type: &'static str,
        event: &'static str,
        #[serde(skip_serializing_if = "no_fields")]
        track: &'a TrackFields,
        #[serde(flatten)]
        extra: Extra<'a>,
    }
    encode(&EventMsg {
        r#type: "event",
        event: event.kind.as_str(),
        track: &event.fields,
        extra: Extra(&event.extra),
    })
}

/// `{"type":"result",…}` line: `ok` with `data` (`null` included), or the
/// error text.
pub fn encode_result(id: u64, result: &Result<Value, String>) -> String {
    #[derive(Serialize)]
    struct ResultMsg<'a> {
        r#type: &'static str,
        id: u64,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<&'a Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<&'a str>,
    }
    encode(&ResultMsg {
        r#type: "result",
        id,
        ok: result.is_ok(),
        data: result.as_ref().ok(),
        error: result.as_ref().err().map(String::as_str),
    })
}

/// `{"type":"bye"}` line.
pub fn encode_bye() -> String {
    "{\"type\":\"bye\"}\n".to_string()
}

/// `data` of a `get_now_playing` result: `{"track":{…},"position_ms":…}`,
/// or `null` when nothing is playing.
pub fn now_playing_data(track: Option<&TrackFields>, position_ms: u64) -> Value {
    let Some(track) = track else {
        return Value::Null;
    };
    let fields: Map<String, Value> = track
        .iter()
        .map(|(k, v)| (k.to_string(), Value::from(v)))
        .collect();
    let mut m = Map::new();
    m.insert("track".into(), Value::Object(fields));
    m.insert("position_ms".into(), Value::from(position_ms));
    Value::Object(m)
}

/// `data` of a `get_state` result:
/// `{"state":"playing","position_ms":…,"volume_db":-2.9}`.
pub fn state_data(state: PlayState, position_ms: u64, volume_db: f32) -> Value {
    let mut m = Map::new();
    m.insert("state".into(), Value::from(state.as_str()));
    m.insert("position_ms".into(), Value::from(position_ms));
    let db = (f64::from(volume_db) * 100.0).round() / 100.0;
    m.insert("volume_db".into(), Value::from(db));
    Value::Object(m)
}

fn no_fields(t: &&TrackFields) -> bool {
    t.is_empty()
}

/// Keys an event's extra values never overwrite.
const RESERVED: [&str; 3] = ["type", "event", "track"];

/// An event's extra values as further keys of the message.
struct Extra<'a>(&'a BTreeMap<String, Value>);

impl Serialize for Extra<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(None)?;
        for (k, v) in self.0 {
            if !RESERVED.contains(&k.as_str()) {
                map.serialize_entry(k, v)?;
            }
        }
        map.end()
    }
}

/// One ASCII line: the JSON of `value` and `\n`.
fn encode(value: &impl Serialize) -> String {
    let mut out = Vec::with_capacity(128);
    let mut ser = serde_json::Serializer::with_formatter(&mut out, AsciiFormatter);
    if let Err(e) = value.serialize(&mut ser) {
        crate::log_error!("plugin message: {e}");
        return String::new();
    }
    out.push(b'\n');
    String::from_utf8(out).unwrap_or_default()
}

/// Compact JSON with every non-ASCII character escaped (`\u00e7`, surrogate
/// pairs above U+FFFF).
struct AsciiFormatter;

impl serde_json::ser::Formatter for AsciiFormatter {
    fn write_string_fragment<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        let mut start = 0;
        for (i, c) in fragment.char_indices() {
            if c.is_ascii() {
                continue;
            }
            writer.write_all(fragment.get(start..i).unwrap_or_default().as_bytes())?;
            let mut units = [0u16; 2];
            for unit in c.encode_utf16(&mut units) {
                write!(writer, "\\u{unit:04x}")?;
            }
            start = i + c.len_utf8();
        }
        writer.write_all(fragment.get(start..).unwrap_or_default().as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::event::EventKind;
    use std::io::Cursor;
    use std::sync::mpsc;

    fn args(json: &str) -> Map<String, Value> {
        match serde_json::from_str(json).unwrap() {
            Value::Object(m) => m,
            _ => panic!("not an object"),
        }
    }

    fn parse(line: &str) -> Result<Option<(u64, Request)>, Rejected> {
        parse_line(line.as_bytes())
    }

    fn rejected(line: &str) -> (Option<u64>, String) {
        match parse(line) {
            Err(r) => (r.id, r.message),
            ok => panic!("{line} was accepted: {ok:?}"),
        }
    }

    #[test]
    fn hello_and_bye() {
        assert_eq!(
            encode_hello(),
            format!(
                "{{\"type\":\"hello\",\"protocol\":1,\"app\":\"Lorem\",\"version\":\"{}\"}}\n",
                crate::build_info::VERSION
            )
        );
        assert_eq!(encode_bye(), "{\"type\":\"bye\"}\n");
    }

    #[test]
    fn events_are_ascii_with_the_track_and_extras() {
        let fields = TrackFields::new()
            .with("artist", "Ilse Corva")
            .with("title", "Çığ — Ünlü 🎵");
        let e = Event::track(EventKind::TrackStarted, fields.clone())
            .with("type", "never written")
            .with("track", 5)
            .with("position_ms", 0);
        let line = encode_event(&e);
        assert_eq!(
            line,
            "{\"type\":\"event\",\"event\":\"track_started\",\"track\":{\"artist\":\"Ilse Corva\",\
             \"title\":\"\\u00c7\\u0131\\u011f \\u2014 \\u00dcnl\\u00fc \\ud83c\\udfb5\"},\
             \"position_ms\":0}\n"
        );
        assert!(line.is_ascii());
        let back: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(back["track"]["title"], "Çığ — Ünlü 🎵");
        assert_eq!(
            encode_event(&Event::state(PlayState::Playing, 1234)),
            "{\"type\":\"event\",\"event\":\"state\",\"position_ms\":1234,\"state\":\"playing\"}\n"
        );
        assert_eq!(
            encode_event(&Event::new(EventKind::LibraryUpdated)),
            "{\"type\":\"event\",\"event\":\"library_updated\"}\n"
        );
    }

    #[test]
    fn results() {
        assert_eq!(
            encode_result(7, &Ok(Value::Null)),
            "{\"type\":\"result\",\"id\":7,\"ok\":true,\"data\":null}\n"
        );
        assert_eq!(
            encode_result(8, &Ok(state_data(PlayState::Paused, 61_000, -2.9))),
            "{\"type\":\"result\",\"id\":8,\"ok\":true,\"data\":{\"position_ms\":61000,\
             \"state\":\"paused\",\"volume_db\":-2.9}}\n"
        );
        assert_eq!(
            encode_result(9, &Err("unknown command \"x\" é".into())),
            "{\"type\":\"result\",\"id\":9,\"ok\":false,\"error\":\"unknown command \\\"x\\\" \\u00e9\"}\n"
        );
        let track = TrackFields::new().with("title", "T");
        assert_eq!(
            now_playing_data(Some(&track), 5).to_string(),
            r#"{"position_ms":5,"track":{"title":"T"}}"#
        );
        assert_eq!(now_playing_data(None, 5), Value::Null);
    }

    #[test]
    fn every_command_parses() {
        let cases: Vec<(&str, Request)> = vec![
            (
                r#"{"type":"command","id":1,"command":"play"}"#,
                Request::Play,
            ),
            (
                r#"{"type":"command","id":1,"command":"pause","args":{}}"#,
                Request::Pause,
            ),
            (
                r#"{"type":"command","id":1,"command":"playpause","args":null}"#,
                Request::PlayPause,
            ),
            (
                r#"{"type":"command","id":1,"command":"stop"}"#,
                Request::Stop,
            ),
            (
                r#"{"type":"command","id":1,"command":"next","extra":true}"#,
                Request::Next,
            ),
            (
                r#"{"type":"command","id":1,"command":"previous"}"#,
                Request::Previous,
            ),
            (
                r#"{"type":"command","id":1,"command":"seek","args":{"position_ms":61000.4}}"#,
                Request::Seek { position_ms: 61000 },
            ),
            (
                r#"{"type":"command","id":1,"command":"set_volume","args":{"db":-6.5}}"#,
                Request::SetVolume { db: -6.5 },
            ),
            (
                r#"{"type":"command","id":1,"command":"set_volume","args":{"db":12}}"#,
                Request::SetVolume { db: 0.0 },
            ),
            (
                r#"{"type":"command","id":1,"command":"set_volume","args":{"db":-100}}"#,
                Request::SetVolume { db: -60.0 },
            ),
            (
                r#"{"type":"command","id":1,"command":"enqueue","args":{"paths":[" C:\\a.flac ","https://x/stream"]}}"#,
                Request::Enqueue {
                    paths: vec![r"C:\a.flac".into(), "https://x/stream".into()],
                },
            ),
            (
                r#"{"type":"command","id":1,"command":"rate","args":{"path":"C:\\a.flac","rating":5}}"#,
                Request::Rate {
                    path: r"C:\a.flac".into(),
                    rating: 5,
                },
            ),
            (
                r#"{"type":"command","id":1,"command":"rate","args":{"path":"C:\\a.flac","rating":0.0}}"#,
                Request::Rate {
                    path: r"C:\a.flac".into(),
                    rating: 0,
                },
            ),
            (
                r#"{"type":"command","id":1,"command":"status","args":{"text":" Synced\r\n12 tracks\t "}}"#,
                Request::Status {
                    text: "Synced  12 tracks".into(),
                },
            ),
            (
                r#"{"type":"command","id":1,"command":"get_now_playing"}"#,
                Request::GetNowPlaying,
            ),
            (
                r#"{"type":"command","id":1,"command":"get_state"}"#,
                Request::GetState,
            ),
        ];
        for (line, want) in cases {
            assert_eq!(parse(line), Ok(Some((1, want.clone()))), "{line}");
        }
        let takes_args = ["seek", "set_volume", "enqueue", "rate", "status"];
        for name in [
            "play",
            "pause",
            "playpause",
            "stop",
            "next",
            "previous",
            "seek",
            "set_volume",
            "enqueue",
            "rate",
            "status",
            "get_now_playing",
            "get_state",
        ] {
            let r = Request::parse(name, &args("{}"));
            assert_eq!(r.is_err(), takes_args.contains(&name), "{name}: {r:?}");
            if let Ok(r) = r {
                assert_eq!(r.name(), name);
            }
        }
        let long = "x".repeat(MAX_STATUS_CHARS + 50);
        match Request::parse("status", &args(&format!(r#"{{"text":"{long}"}}"#))) {
            Ok(Request::Status { text }) => assert_eq!(text.chars().count(), MAX_STATUS_CHARS),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn bad_arguments_are_answered_with_the_id() {
        let cases = [
            (
                r#"{"type":"command","id":3,"command":"seek"}"#,
                "seek: missing \"position_ms\"",
            ),
            (
                r#"{"type":"command","id":3,"command":"seek","args":{"position_ms":-5}}"#,
                "seek: \"position_ms\" must not be negative",
            ),
            (
                r#"{"type":"command","id":3,"command":"seek","args":{"position_ms":"10"}}"#,
                "seek: \"position_ms\" must be a number",
            ),
            (
                r#"{"type":"command","id":3,"command":"set_volume","args":{"db":null}}"#,
                "set_volume: missing \"db\"",
            ),
            (
                r#"{"type":"command","id":3,"command":"enqueue","args":{"paths":"C:\\a.flac"}}"#,
                "enqueue: \"paths\" must be a list of text",
            ),
            (
                r#"{"type":"command","id":3,"command":"enqueue","args":{"paths":[]}}"#,
                "enqueue: \"paths\" is empty",
            ),
            (
                r#"{"type":"command","id":3,"command":"enqueue","args":{"paths":["a"," "]}}"#,
                "enqueue: every path must be non-empty text",
            ),
            (
                r#"{"type":"command","id":3,"command":"enqueue","args":{"paths":["a\u0000b"]}}"#,
                "enqueue: every path must be non-empty text",
            ),
            (
                r#"{"type":"command","id":3,"command":"rate","args":{"path":"a","rating":6}}"#,
                "rate: \"rating\" must be a whole number from 0 to 5",
            ),
            (
                r#"{"type":"command","id":3,"command":"rate","args":{"path":"a","rating":2.5}}"#,
                "rate: \"rating\" must be a whole number from 0 to 5",
            ),
            (
                r#"{"type":"command","id":3,"command":"rate","args":{"rating":2}}"#,
                "rate: missing \"path\"",
            ),
            (
                r#"{"type":"command","id":3,"command":"status","args":{"text":5}}"#,
                "status: \"text\" must be text",
            ),
            (
                r#"{"type":"command","id":3,"command":"explode"}"#,
                "unknown command \"explode\"",
            ),
            (
                r#"{"type":"command","id":3,"command":"play","args":[1]}"#,
                "\"args\" must be an object",
            ),
            (r#"{"type":"command","id":3}"#, "missing \"command\""),
            (
                r#"{"type":"query","id":3}"#,
                "unknown message type \"query\"",
            ),
            (r#"{"id":3,"command":"play"}"#, "missing \"type\""),
        ];
        for (line, message) in cases {
            assert_eq!(rejected(line), (Some(3), message.to_string()), "{line}");
        }
        let many = format!(
            r#"{{"type":"command","id":4,"command":"enqueue","args":{{"paths":[{}]}}}}"#,
            vec!["\"a\""; MAX_ENQUEUE + 1].join(",")
        );
        assert_eq!(
            rejected(&many),
            (Some(4), format!("enqueue: more than {MAX_ENQUEUE} paths"))
        );
    }

    #[test]
    fn lines_without_a_usable_id_are_only_logged() {
        for line in [
            r#"{"type":"command","command":"play"}"#,
            r#"{"type":"command","id":-1,"command":"play"}"#,
            r#"{"type":"command","id":1.5,"command":"play"}"#,
            r#"{"type":"command","id":"7","command":"play"}"#,
            "[1,2,3]",
            "\"text\"",
            "not json at all",
            "running 1 test",
        ] {
            assert_eq!(rejected(line).0, None, "{line}");
        }
        // Invalid JSON whose id can still be read is answered.
        let (id, message) = rejected(r#"{"type":"command","id":12,"command":"play",}"#);
        assert_eq!(id, Some(12));
        assert!(message.starts_with("invalid JSON: "), "{message}");
    }

    #[test]
    fn blank_lines_bom_crlf_and_bad_utf8() {
        assert_eq!(parse(""), Ok(None));
        assert_eq!(parse("  \r"), Ok(None));
        assert_eq!(
            parse("\u{feff}{\"type\":\"command\",\"id\":2,\"command\":\"stop\"}\r"),
            Ok(Some((2, Request::Stop)))
        );
        let mut raw =
            br#"{"type":"command","id":5,"command":"status","args":{"text":"caf"#.to_vec();
        raw.extend_from_slice(&[0xE9, b'"', b'}', b'}']);
        assert_eq!(
            parse_line(&raw),
            Ok(Some((
                5,
                Request::Status {
                    text: "caf\u{fffd}".into()
                }
            )))
        );
    }

    #[test]
    fn find_id_reads_only_the_top_level() {
        assert_eq!(find_id(br#"{"id":42}"#), Some(42));
        assert_eq!(
            find_id(br#" { "type" : "command" , "id" : 7 , "x":"#),
            Some(7)
        );
        assert_eq!(
            find_id(br#"{"args":{"id":1,"list":[{"id":2}]},"note":"\"id\":3","id":4"#),
            Some(4)
        );
        assert_eq!(find_id(br#"{"type":"command","args":{"id":1}"#), None);
        assert_eq!(find_id(br#"{"id":-3}"#), None);
        assert_eq!(find_id(br#"{"id":3.0}"#), None);
        assert_eq!(find_id(br#"{"id":"3"}"#), None);
        assert_eq!(
            find_id(br#"{"x":true,"y":null,"z":-1.5e3,"id":9}"#),
            Some(9)
        );
        assert_eq!(find_id(br#"{"text":"unterminated"#), None);
        assert_eq!(find_id(b"[1]"), None);
        assert_eq!(find_id(b""), None);
        assert_eq!(find_id(br#"{"id":99999999999999999999999}"#), None);
    }

    #[test]
    fn read_line_limits_and_endings() {
        let data = b"one\r\ntwo\n\nthree-is-long\nlast";
        let mut r = Cursor::new(&data[..]);
        let mut buf = Vec::new();
        fn next(r: &mut Cursor<&[u8]>, buf: &mut Vec<u8>) -> (Line, String) {
            let l = read_line(r, 6, 3, buf).unwrap();
            (l, String::from_utf8_lossy(buf).into_owned())
        }
        assert_eq!(next(&mut r, &mut buf), (Line::Complete, "one\r".into()));
        assert_eq!(next(&mut r, &mut buf), (Line::Complete, "two".into()));
        assert_eq!(next(&mut r, &mut buf), (Line::Complete, "".into()));
        assert_eq!(next(&mut r, &mut buf), (Line::TooLong, "thr".into()));
        assert_eq!(next(&mut r, &mut buf), (Line::Complete, "last".into()));
        assert_eq!(next(&mut r, &mut buf), (Line::Eof, "".into()));
        // A long line spread over many small reads is still one line.
        let mut small = BufReader::with_capacity(4, Cursor::new(b"abcdefghij\nk\n".to_vec()));
        assert_eq!(
            read_line(&mut small, 100, 0, &mut buf).unwrap(),
            Line::Complete
        );
        assert_eq!(buf, b"abcdefghij");
        assert_eq!(
            read_line(&mut small, 5, 2, &mut buf).unwrap(),
            Line::Complete
        );
        assert_eq!(buf, b"k");
        let mut over = BufReader::with_capacity(4, Cursor::new(b"abcdefghij".to_vec()));
        assert_eq!(read_line(&mut over, 5, 2, &mut buf).unwrap(), Line::TooLong);
        assert_eq!(buf, b"ab");
        assert_eq!(read_line(&mut over, 5, 2, &mut buf).unwrap(), Line::Eof);
    }

    /// Collects what [`read_messages`] reports.
    #[derive(Default)]
    struct Sink {
        commands: Vec<(u64, Request)>,
        rejects: Vec<(u64, String)>,
        ignored: Vec<String>,
        accept: usize,
    }

    impl Inbound for Sink {
        fn command(&mut self, id: u64, request: Request) -> bool {
            self.commands.push((id, request));
            self.commands.len() < self.accept
        }
        fn reject(&mut self, id: u64, message: String) {
            self.rejects.push((id, message));
        }
        fn ignore(&mut self, message: String) {
            self.ignored.push(message);
        }
    }

    #[test]
    fn reading_a_stream_of_mixed_lines() {
        let mut input = Vec::new();
        input.extend_from_slice(b"running 1 test\n");
        input.extend_from_slice(b"{\"type\":\"command\",\"id\":1,\"command\":\"play\"}\n");
        input.extend_from_slice(b"\r\n");
        // Over the limit, with its id at the start: answered.
        input.extend_from_slice(
            b"{\"id\":2,\"type\":\"command\",\"command\":\"status\",\"args\":{\"text\":\"",
        );
        input.extend(std::iter::repeat_n(b'x', MAX_LINE));
        input.extend_from_slice(b"\"}}\n");
        // Over the limit without an id: logged.
        input.extend(std::iter::repeat_n(b' ', MAX_LINE + 1));
        input.extend_from_slice(b"\n");
        input.extend_from_slice(b"{\"type\":\"command\",\"id\":3,\"command\":\"nope\"}\n");
        input.extend_from_slice(
            b"{\"type\":\"command\",\"id\":4,\"command\":\"seek\",\"args\":{\"position_ms\":5}}\n",
        );
        input.extend_from_slice(b"{\"type\":\"command\",\"id\":5,\"command\":\"stop\"}");
        let mut sink = Sink {
            accept: 2,
            ..Sink::default()
        };
        read_messages(Cursor::new(input), &mut sink);
        // Forwarding stopped after the second command; the stream was still read.
        assert_eq!(
            sink.commands,
            [(1, Request::Play), (4, Request::Seek { position_ms: 5 })]
        );
        assert_eq!(
            sink.rejects,
            [
                (2, format!("line longer than {MAX_LINE} bytes")),
                (3, "unknown command \"nope\"".to_string()),
            ]
        );
        assert_eq!(sink.ignored.len(), 2, "{:?}", sink.ignored);
        assert!(sink.ignored[0].starts_with("invalid JSON"));
        assert_eq!(
            sink.ignored[1],
            format!("line longer than {MAX_LINE} bytes")
        );
    }

    #[test]
    fn writing_through_an_in_memory_pipe() {
        let (reader, writer) = std::io::pipe().unwrap();
        let (tx, rx) = mpsc::sync_channel(8);
        let thread = std::thread::spawn(move || write_messages(writer, rx));
        tx.send(Outbound::Line(encode_hello().into())).unwrap();
        tx.send(Outbound::Line(encode_result(1, &Ok(Value::Null)).into()))
            .unwrap();
        tx.send(Outbound::Close).unwrap();
        tx.send(Outbound::Line(encode_bye().into())).ok();
        thread.join().unwrap();
        // Close dropped the writer: the reader sees the end after two lines.
        let mut r = BufReader::new(reader);
        let mut buf = Vec::new();
        let mut lines = Vec::new();
        while read_line(&mut r, MAX_LINE, 0, &mut buf).unwrap() == Line::Complete {
            lines.push(String::from_utf8(buf.clone()).unwrap());
        }
        assert_eq!(lines.len(), 2);
        let hello: Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(hello["type"], "hello");
        assert_eq!(hello["protocol"], 1);
        assert_eq!(hello["app"], "Lorem");
        assert_eq!(
            lines[1],
            r#"{"type":"result","id":1,"ok":true,"data":null}"#
        );
    }
}

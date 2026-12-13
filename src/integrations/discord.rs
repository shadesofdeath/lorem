//! Discord Rich Presence IPC, protocol part (README §16): frame encoding,
//! handshake and `SET_ACTIVITY` payloads, pipe names. The named-pipe I/O
//! lives in `sys`; the caller retries a missing pipe every
//! [`RETRY_INTERVAL_S`] seconds and clears the activity on pause/stop.

use serde_json::{json, Map, Value};

pub const OP_HANDSHAKE: u32 = 0;
pub const OP_FRAME: u32 = 1;
pub const OP_CLOSE: u32 = 2;
pub const OP_PING: u32 = 3;
pub const OP_PONG: u32 = 4;

/// Delay between connection attempts while Discord is not running.
pub const RETRY_INTERVAL_S: u64 = 30;
/// Discord's limit for activity strings.
pub const MAX_TEXT_LEN: usize = 128;
/// Discord rejects shorter `details` / `state` strings.
pub const MIN_TEXT_LEN: usize = 2;
/// Activity type "Listening to".
pub const ACTIVITY_LISTENING: u32 = 2;

/// One IPC frame: opcode (u32 LE) + payload length (u32 LE) + UTF-8 JSON.
pub fn encode_frame(opcode: u32, json: &str) -> Vec<u8> {
    let len = u32::try_from(json.len()).unwrap_or(u32::MAX);
    let mut frame = Vec::with_capacity(json.len().saturating_add(8));
    frame.extend_from_slice(&opcode.to_le_bytes());
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(json.as_bytes());
    frame
}

/// Decodes the frame at the start of `buf`: `(opcode, json, bytes consumed)`,
/// or `None` while the frame is incomplete. Invalid UTF-8 is replaced.
/// Callers should cap their read buffer, as the length field is trusted.
pub fn decode_frame(buf: &[u8]) -> Option<(u32, String, usize)> {
    let opcode = u32::from_le_bytes(buf.get(0..4)?.try_into().ok()?);
    let len = u32::from_le_bytes(buf.get(4..8)?.try_into().ok()?);
    let len = usize::try_from(len).ok()?;
    let end = len.checked_add(8)?;
    let payload = buf.get(8..end)?;
    Some((opcode, String::from_utf8_lossy(payload).into_owned(), end))
}

/// Handshake payload (sent with [`OP_HANDSHAKE`]): `{"v":1,"client_id":"…"}`.
pub fn handshake_json(client_id: &str) -> String {
    json!({ "v": 1, "client_id": client_id.trim() }).to_string()
}

/// `SET_ACTIVITY` command (sent with [`OP_FRAME`]):
/// `{"cmd":"SET_ACTIVITY","args":{"pid":…,"activity":{"type":2,"details":…,
/// "state":…,"timestamps":{"start":…,"end":…}}},"nonce":…}`.
///
/// `details` (the title) and `state` (`by <artist>`) are truncated to 128
/// UTF-16 units (ending in `…`), padded to 2 characters with zero-width
/// spaces when shorter, and left out when blank; timestamps are Unix
/// milliseconds and left out when `None`.
pub fn set_activity_json(
    pid: u32,
    nonce: &str,
    details: &str,
    state: &str,
    start_unix_ms: Option<i64>,
    end_unix_ms: Option<i64>,
) -> String {
    let mut activity = Map::new();
    activity.insert("type".into(), json!(ACTIVITY_LISTENING));
    if let Some(details) = activity_text(details) {
        activity.insert("details".into(), Value::String(details));
    }
    if let Some(state) = activity_text(state) {
        activity.insert("state".into(), Value::String(state));
    }
    let mut timestamps = Map::new();
    if let Some(start) = start_unix_ms {
        timestamps.insert("start".into(), json!(start));
    }
    if let Some(end) = end_unix_ms {
        timestamps.insert("end".into(), json!(end));
    }
    if !timestamps.is_empty() {
        activity.insert("timestamps".into(), Value::Object(timestamps));
    }
    json!({
        "cmd": "SET_ACTIVITY",
        "args": { "pid": pid, "activity": Value::Object(activity) },
        "nonce": nonce,
    })
    .to_string()
}

/// `SET_ACTIVITY` without an activity, which clears the presence.
pub fn clear_activity_json(pid: u32, nonce: &str) -> String {
    json!({ "cmd": "SET_ACTIVITY", "args": { "pid": pid }, "nonce": nonce }).to_string()
}

/// `\\.\pipe\discord-ipc-0` … `\\.\pipe\discord-ipc-9`, in connection order.
pub fn pipe_names() -> Vec<String> {
    (0..10)
        .map(|i| format!(r"\\.\pipe\discord-ipc-{i}"))
        .collect()
}

/// What an incoming frame payload means to the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Handshake accepted (`"evt":"READY"`): activities may be sent now.
    Ready,
    /// `"evt":"ERROR"` with Discord's code and message.
    Error { code: i64, message: String },
    /// Anything else (command acknowledgements and the like).
    Other,
}

/// Classifies a payload received from Discord.
pub fn parse_event(json: &str) -> Event {
    let Ok(value) = serde_json::from_str::<Value>(json) else {
        return Event::Other;
    };
    match value.get("evt").and_then(Value::as_str) {
        Some("READY") => Event::Ready,
        Some("ERROR") => {
            let data = value.get("data");
            Event::Error {
                code: data
                    .and_then(|d| d.get("code"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
                message: data
                    .and_then(|d| d.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            }
        }
        _ => Event::Other,
    }
}

/// Trimmed text fitting Discord's limits, or `None` when blank.
fn activity_text(s: &str) -> Option<String> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let mut text = truncate_utf16(s, MAX_TEXT_LEN);
    let chars = text.chars().count();
    if chars < MIN_TEXT_LEN {
        text.extend(std::iter::repeat_n('\u{200B}', MIN_TEXT_LEN - chars));
    }
    Some(text)
}

/// `s` cut to at most `max` UTF-16 code units, ending in `…` when cut.
fn truncate_utf16(s: &str, max: usize) -> String {
    if s.encode_utf16().count() <= max {
        return s.to_string();
    }
    let budget = max.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let width = c.len_utf16();
        if used + width > budget {
            break;
        }
        used += width;
        out.push(c);
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> Value {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn opcodes() {
        assert_eq!(
            [OP_HANDSHAKE, OP_FRAME, OP_CLOSE, OP_PING, OP_PONG],
            [0, 1, 2, 3, 4]
        );
    }

    #[test]
    fn frame_encoding_layout() {
        let frame = encode_frame(OP_FRAME, r#"{"a":1}"#);
        assert_eq!(&frame[..8], &[1, 0, 0, 0, 7, 0, 0, 0]);
        assert_eq!(&frame[8..], br#"{"a":1}"#);
        let big = encode_frame(0x0102_0304, &"x".repeat(300));
        assert_eq!(&big[..8], &[4, 3, 2, 1, 0x2C, 0x01, 0, 0]);
        assert_eq!(big.len(), 308);
        assert_eq!(encode_frame(OP_PING, ""), vec![3, 0, 0, 0, 0, 0, 0, 0]);
        // Length counts UTF-8 bytes, not characters.
        assert_eq!(encode_frame(OP_FRAME, "ş")[4], 2);
    }

    #[test]
    fn frame_decoding() {
        let hello = encode_frame(OP_HANDSHAKE, &handshake_json("123"));
        let pong = encode_frame(OP_PONG, "{}");
        let mut stream = hello.clone();
        stream.extend_from_slice(&pong);

        let (op, json, used) = decode_frame(&stream).unwrap();
        assert_eq!((op, used), (OP_HANDSHAKE, hello.len()));
        assert_eq!(json, handshake_json("123"));
        let (op, json, used) = decode_frame(&stream[used..]).unwrap();
        assert_eq!((op, json.as_str(), used), (OP_PONG, "{}", 10));

        for cut in 0..hello.len() {
            assert_eq!(decode_frame(&hello[..cut]), None, "cut at {cut}");
        }
        assert_eq!(decode_frame(&[0xFF; 8]), None);
        assert_eq!(
            decode_frame(&[1, 0, 0, 0, 2, 0, 0, 0, 0xC3, 0x28])
                .unwrap()
                .1,
            "\u{FFFD}("
        );
    }

    #[test]
    fn handshake_payload() {
        assert_eq!(
            parse(&handshake_json("1234567890")),
            json!({ "v": 1, "client_id": "1234567890" })
        );
        assert_eq!(parse(&handshake_json(r#"a"b"#))["client_id"], r#"a"b"#);
    }

    #[test]
    fn set_activity_payload() {
        let json = parse(&set_activity_json(
            4242,
            "n-1",
            "Harbour Lights",
            "by Northern Static",
            Some(1_765_000_000_000),
            Some(1_765_000_296_000),
        ));
        assert_eq!(
            json,
            json!({
                "cmd": "SET_ACTIVITY",
                "args": {
                    "pid": 4242,
                    "activity": {
                        "type": 2,
                        "details": "Harbour Lights",
                        "state": "by Northern Static",
                        "timestamps": { "start": 1_765_000_000_000_i64, "end": 1_765_000_296_000_i64 }
                    }
                },
                "nonce": "n-1"
            })
        );
    }

    #[test]
    fn activity_text_limits() {
        let long = "ş".repeat(200);
        let json = parse(&set_activity_json(1, "n", &long, "x", None, None));
        let activity = &json["args"]["activity"];
        let details = activity["details"].as_str().unwrap();
        assert_eq!(details.chars().count(), 128);
        assert!(details.ends_with('…'));
        assert_eq!(activity["state"], "x\u{200B}");
        assert!(activity.get("timestamps").is_none());

        // Astral characters count as two UTF-16 units.
        let emoji = "🎵".repeat(100);
        let json = parse(&set_activity_json(1, "n", &emoji, "ok", Some(5), None));
        let details = json["args"]["activity"]["details"].as_str().unwrap();
        assert!(details.encode_utf16().count() <= 128);
        assert_eq!(details.chars().count(), 64);
        assert_eq!(
            json["args"]["activity"]["timestamps"],
            json!({ "start": 5 })
        );

        let exact = "a".repeat(128);
        let json = parse(&set_activity_json(1, "n", &exact, "  ", None, None));
        assert_eq!(json["args"]["activity"]["details"], exact.as_str());
        assert!(json["args"]["activity"].get("state").is_none());
        let quotes = parse(&set_activity_json(
            1,
            "n",
            r#"Say "Hi" \o/"#,
            "by Me",
            None,
            None,
        ));
        assert_eq!(quotes["args"]["activity"]["details"], r#"Say "Hi" \o/"#);
    }

    #[test]
    fn clear_activity_payload() {
        assert_eq!(
            parse(&clear_activity_json(77, "n-2")),
            json!({ "cmd": "SET_ACTIVITY", "args": { "pid": 77 }, "nonce": "n-2" })
        );
    }

    #[test]
    fn pipe_name_list() {
        let names = pipe_names();
        assert_eq!(names.len(), 10);
        assert_eq!(names[0], r"\\.\pipe\discord-ipc-0");
        assert_eq!(names[9], r"\\.\pipe\discord-ipc-9");
    }

    #[test]
    fn incoming_events() {
        assert_eq!(
            parse_event(
                r#"{"cmd":"DISPATCH","data":{"v":1,"user":{"id":"1"}},"evt":"READY","nonce":null}"#
            ),
            Event::Ready
        );
        assert_eq!(
            parse_event(
                r#"{"cmd":"DISPATCH","data":{"code":4000,"message":"Invalid Client ID"},"evt":"ERROR"}"#
            ),
            Event::Error {
                code: 4000,
                message: "Invalid Client ID".into()
            }
        );
        assert_eq!(
            parse_event(r#"{"cmd":"SET_ACTIVITY","evt":null,"nonce":"n"}"#),
            Event::Other
        );
        assert_eq!(parse_event("garbage"), Event::Other);
    }
}

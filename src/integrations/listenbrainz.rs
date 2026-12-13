//! ListenBrainz API (README §16): token validation and listen submission
//! (`single`, `playing_now`, `import`) with `Authorization: Token <token>`.

use std::fmt;

use serde::Serialize;
use serde_json::Value;

use crate::integrations::scrobble::ScrobbleItem;
use crate::net::http::{self, Http, NetError, Request, Response};

/// API root.
pub const API_ROOT: &str = "https://api.listenbrainz.org";
/// Most listens accepted by one `import` submission.
pub const MAX_LISTENS_PER_REQUEST: usize = 1000;
/// `additional_info.submission_client`.
pub const SUBMISSION_CLIENT: &str = "Lorem";

/// `listen_type` of a submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListenType {
    /// One finished listen.
    Single,
    /// The track that just started (no `listened_at`, not stored as a listen).
    PlayingNow,
    /// Several finished listens at once (offline queue).
    Import,
}

impl ListenType {
    /// API value.
    pub fn as_str(self) -> &'static str {
        match self {
            ListenType::Single => "single",
            ListenType::PlayingNow => "playing_now",
            ListenType::Import => "import",
        }
    }
}

/// ListenBrainz failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LbError {
    Net(NetError),
    /// HTTP error without a ListenBrainz error body.
    Status(u16),
    /// Error body (`{"code": …, "error": "…"}`); `code` is the HTTP status.
    Api {
        code: u16,
        message: String,
    },
    /// Unexpected response body.
    Parse(String),
    /// No user token configured.
    NoToken,
    /// Listens that cannot be submitted as given (count or missing fields).
    InvalidBatch(String),
}

impl LbError {
    /// Temporary failure worth retrying: transport errors, HTTP 5xx/429 and
    /// unreadable responses.
    pub fn is_retryable(&self) -> bool {
        match self {
            LbError::Net(_) | LbError::Parse(_) => true,
            LbError::Status(code) | LbError::Api { code, .. } => *code >= 500 || *code == 429,
            LbError::NoToken | LbError::InvalidBatch(_) => false,
        }
    }

    /// The token is missing or was rejected (HTTP 401).
    pub fn is_auth(&self) -> bool {
        match self {
            LbError::NoToken => true,
            LbError::Status(code) | LbError::Api { code, .. } => *code == 401,
            _ => false,
        }
    }
}

impl fmt::Display for LbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LbError::Net(e) => write!(f, "ListenBrainz: {e}"),
            // In the interface language (§18): shown in Preferences › Integrations.
            LbError::Status(status) => f.write_str(&crate::t!("net.lb_http", status = status)),
            LbError::Api { code, message } => {
                f.write_str(&crate::t!("net.lb_error", code = code, message = message))
            }
            LbError::Parse(msg) => f.write_str(&crate::t!("net.lb_invalid", message = msg)),
            LbError::NoToken => f.write_str(crate::t!("net.lb_no_token")),
            LbError::InvalidBatch(msg) => {
                f.write_str(&crate::t!("net.lb_invalid_batch", message = msg))
            }
        }
    }
}

impl std::error::Error for LbError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LbError::Net(e) => Some(e),
            _ => None,
        }
    }
}

impl From<NetError> for LbError {
    fn from(e: NetError) -> Self {
        LbError::Net(e)
    }
}

/// `GET /1/validate-token`: `Some(user_name)` for a valid token, `None` for
/// an invalid one (including HTTP 401). A blank token is `None` without a
/// request.
pub fn validate_token(http: &dyn Http, token: &str) -> Result<Option<String>, LbError> {
    let token = token.trim();
    if token.is_empty() {
        return Ok(None);
    }
    let req = Request::get(format!("{API_ROOT}/1/validate-token"))
        .header("Authorization", &format!("Token {token}"))
        .header("Accept", "application/json");
    let resp = http::fetch(http, &req)?;
    if resp.status == 401 {
        return Ok(None);
    }
    let value = json_body(&resp)?;
    if value.get("valid").and_then(Value::as_bool) != Some(true) {
        return Ok(None);
    }
    Ok(value
        .get("user_name")
        .and_then(Value::as_str)
        .map(str::to_string))
}

/// `POST /1/submit-listens`. `Single` and `PlayingNow` take exactly one item,
/// `Import` up to [`MAX_LISTENS_PER_REQUEST`]; every item needs an artist and
/// a title. An empty slice sends nothing.
pub fn submit(
    http: &dyn Http,
    token: &str,
    listen_type: ListenType,
    items: &[ScrobbleItem],
) -> Result<(), LbError> {
    let token = token.trim();
    if token.is_empty() {
        return Err(LbError::NoToken);
    }
    if items.is_empty() {
        return Ok(());
    }
    let max = match listen_type {
        ListenType::Single | ListenType::PlayingNow => 1,
        ListenType::Import => MAX_LISTENS_PER_REQUEST,
    };
    if items.len() > max {
        return Err(LbError::InvalidBatch(format!(
            "{} accepts at most {max} listen(s), got {}",
            listen_type.as_str(),
            items.len()
        )));
    }
    if items
        .iter()
        .any(|i| i.artist.trim().is_empty() || i.title.trim().is_empty())
    {
        return Err(LbError::InvalidBatch(
            "listen without artist or title".into(),
        ));
    }
    let req = Request::post(
        format!("{API_ROOT}/1/submit-listens"),
        payload_json(listen_type, items).into_bytes(),
    )
    .header("Authorization", &format!("Token {token}"))
    .header("Content-Type", "application/json");
    let resp = http::fetch(http, &req)?;
    json_body(&resp).map(|_| ())
}

#[derive(Serialize)]
struct Submission<'a> {
    listen_type: &'static str,
    payload: Vec<Listen<'a>>,
}

#[derive(Serialize)]
struct Listen<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    listened_at: Option<i64>,
    track_metadata: TrackMetadata<'a>,
}

#[derive(Serialize)]
struct TrackMetadata<'a> {
    artist_name: &'a str,
    track_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    release_name: Option<&'a str>,
    additional_info: AdditionalInfo,
}

#[derive(Serialize)]
struct AdditionalInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tracknumber: Option<u32>,
    submission_client: &'static str,
    submission_client_version: &'static str,
}

/// Request body of [`submit`]: `{"listen_type": …, "payload": [{"listened_at":
/// …, "track_metadata": {"artist_name", "track_name", "release_name",
/// "additional_info": {"duration_ms", "tracknumber", "submission_client":
/// "Lorem", "submission_client_version"}}}]}`. `playing_now` listens carry no
/// `listened_at`; unknown album, duration and track number are left out.
pub fn payload_json(listen_type: ListenType, items: &[ScrobbleItem]) -> String {
    let payload = items
        .iter()
        .map(|item| {
            let album = item.album.trim();
            Listen {
                listened_at: (listen_type != ListenType::PlayingNow).then_some(item.timestamp),
                track_metadata: TrackMetadata {
                    artist_name: item.artist.trim(),
                    track_name: item.title.trim(),
                    release_name: (!album.is_empty()).then_some(album),
                    additional_info: AdditionalInfo {
                        duration_ms: (item.duration_s > 0)
                            .then(|| u64::from(item.duration_s) * 1000),
                        tracknumber: item.track_no.filter(|n| *n > 0),
                        submission_client: SUBMISSION_CLIENT,
                        submission_client_version: env!("CARGO_PKG_VERSION"),
                    },
                },
            }
        })
        .collect();
    let submission = Submission {
        listen_type: listen_type.as_str(),
        payload,
    };
    serde_json::to_string(&submission).unwrap_or_default()
}

/// Success: the JSON body (`Value::Null` if empty or not JSON). Failure: an
/// `Api` error when the body carries `"error"`, else `Status`.
fn json_body(resp: &Response) -> Result<Value, LbError> {
    let value = serde_json::from_str::<Value>(&resp.text()).ok();
    if resp.is_success() {
        return Ok(value.unwrap_or(Value::Null));
    }
    let message = value
        .as_ref()
        .and_then(|v| v.get("error"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Err(match message {
        Some(message) => LbError::Api {
            code: resp.status,
            message,
        },
        None => LbError::Status(resp.status),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::http::{Method, MockHttp};

    fn item(title: &str, timestamp: i64) -> ScrobbleItem {
        ScrobbleItem {
            artist: "Northern Static".into(),
            title: title.into(),
            album: "Low Tide Radio".into(),
            album_artist: "Northern Static".into(),
            track_no: Some(1),
            duration_s: 296,
            timestamp,
        }
    }

    fn parse(json: &str) -> Value {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn single_payload() {
        let json = parse(&payload_json(
            ListenType::Single,
            &[item("Harbour Lights", 1_765_000_000)],
        ));
        let expected = serde_json::json!({
            "listen_type": "single",
            "payload": [{
                "listened_at": 1_765_000_000,
                "track_metadata": {
                    "artist_name": "Northern Static",
                    "track_name": "Harbour Lights",
                    "release_name": "Low Tide Radio",
                    "additional_info": {
                        "duration_ms": 296_000,
                        "tracknumber": 1,
                        "submission_client": "Lorem",
                        "submission_client_version": env!("CARGO_PKG_VERSION"),
                    }
                }
            }]
        });
        assert_eq!(json, expected);
    }

    #[test]
    fn playing_now_has_no_timestamp_and_unknowns_are_omitted() {
        let bare = ScrobbleItem {
            artist: "A".into(),
            title: "T".into(),
            timestamp: 42,
            ..ScrobbleItem::default()
        };
        let json = parse(&payload_json(ListenType::PlayingNow, &[bare]));
        assert_eq!(json["listen_type"], "playing_now");
        let listen = &json["payload"][0];
        assert!(listen.get("listened_at").is_none());
        let meta = &listen["track_metadata"];
        assert!(meta.get("release_name").is_none());
        let info = meta["additional_info"].as_object().unwrap();
        assert!(!info.contains_key("duration_ms"));
        assert!(!info.contains_key("tracknumber"));
        assert_eq!(info["submission_client"], "Lorem");
    }

    #[test]
    fn import_payload_has_all_listens() {
        let json = parse(&payload_json(
            ListenType::Import,
            &[item("Harbour Lights", 10), item("Static Bloom", 20)],
        ));
        assert_eq!(json["listen_type"], "import");
        let payload = json["payload"].as_array().unwrap();
        assert_eq!(payload.len(), 2);
        assert_eq!(payload[1]["listened_at"], 20);
        assert_eq!(payload[1]["track_metadata"]["track_name"], "Static Bloom");
    }

    #[test]
    fn submit_posts_payload_with_token() {
        let mock = MockHttp::new();
        mock.on(
            "https://api.listenbrainz.org/1/submit-listens",
            200,
            r#"{"status":"ok"}"#,
        );
        let items = [item("Harbour Lights", 1_765_000_000)];
        submit(&mock, " abc-123 ", ListenType::Single, &items).unwrap();
        let req = &mock.requests()[0];
        assert_eq!(req.method, Method::Post);
        assert_eq!(req.url, "https://api.listenbrainz.org/1/submit-listens");
        assert_eq!(req.header_value("Authorization"), Some("Token abc-123"));
        assert_eq!(req.header_value("Content-Type"), Some("application/json"));
        assert_eq!(req.body_text(), payload_json(ListenType::Single, &items));
    }

    #[test]
    fn submit_validates_batches() {
        let mock = MockHttp::new();
        let two = [item("A", 1), item("B", 2)];
        assert!(matches!(
            submit(&mock, "t", ListenType::Single, &two),
            Err(LbError::InvalidBatch(_))
        ));
        assert!(matches!(
            submit(&mock, "t", ListenType::PlayingNow, &two),
            Err(LbError::InvalidBatch(_))
        ));
        let mut untitled = item("", 1);
        untitled.title = " ".into();
        assert!(matches!(
            submit(&mock, "t", ListenType::Import, &[untitled]),
            Err(LbError::InvalidBatch(_))
        ));
        let too_many: Vec<ScrobbleItem> = (0..1001).map(|i| item("x", i)).collect();
        assert!(matches!(
            submit(&mock, "t", ListenType::Import, &too_many),
            Err(LbError::InvalidBatch(_))
        ));
        assert_eq!(submit(&mock, "t", ListenType::Import, &[]), Ok(()));
        let err = submit(&mock, "  ", ListenType::Single, &two[..1]).unwrap_err();
        assert_eq!(err, LbError::NoToken);
        assert!(err.is_auth());
        assert_eq!(mock.request_count(), 0);

        mock.on(API_ROOT, 200, r#"{"status":"ok"}"#);
        submit(&mock, "t", ListenType::Import, &two).unwrap();
        assert_eq!(mock.request_count(), 1);
    }

    #[test]
    fn submit_errors() {
        let mock = MockHttp::new();
        mock.on(
            API_ROOT,
            401,
            r#"{"code":401,"error":"Invalid authorization token."}"#,
        );
        let err = submit(&mock, "bad", ListenType::Single, &[item("A", 1)]).unwrap_err();
        assert_eq!(
            err,
            LbError::Api {
                code: 401,
                message: "Invalid authorization token.".into()
            }
        );
        assert!(err.is_auth());
        assert!(!err.is_retryable());

        let mock = MockHttp::new();
        mock.on(API_ROOT, 429, "");
        let err = submit(&mock, "t", ListenType::Single, &[item("A", 1)]).unwrap_err();
        assert_eq!(err, LbError::Status(429));
        assert!(err.is_retryable());

        let mock = MockHttp::new();
        mock.on(
            API_ROOT,
            400,
            r#"{"code":400,"error":"JSON document may only contain listen_type"}"#,
        );
        let err = submit(&mock, "t", ListenType::Single, &[item("A", 1)]).unwrap_err();
        assert!(!err.is_retryable() && !err.is_auth());
        assert_eq!(
            err.to_string(),
            "ListenBrainz error 400: JSON document may only contain listen_type"
        );

        let mock = MockHttp::new();
        mock.on_error(API_ROOT, NetError::Timeout);
        let err = submit(&mock, "t", ListenType::PlayingNow, &[item("A", 1)]).unwrap_err();
        assert!(err.is_retryable());
        assert_eq!(err, LbError::Net(NetError::Timeout));
    }

    #[test]
    fn validate_token_results() {
        let mock = MockHttp::new();
        mock.on(
            "https://api.listenbrainz.org/1/validate-token",
            200,
            r#"{"code":200,"message":"Token valid.","valid":true,"user_name":"berk"}"#,
        );
        assert_eq!(validate_token(&mock, "tok").unwrap(), Some("berk".into()));
        let req = &mock.requests()[0];
        assert_eq!(req.method, Method::Get);
        assert_eq!(req.url, "https://api.listenbrainz.org/1/validate-token");
        assert_eq!(req.header_value("authorization"), Some("Token tok"));

        let invalid = MockHttp::new();
        invalid.on(
            API_ROOT,
            200,
            r#"{"code":200,"message":"Token invalid.","valid":false}"#,
        );
        assert_eq!(validate_token(&invalid, "tok").unwrap(), None);

        let unauthorized = MockHttp::new();
        unauthorized.on(API_ROOT, 401, r#"{"code":401,"error":"Unauthorized"}"#);
        assert_eq!(validate_token(&unauthorized, "tok").unwrap(), None);

        assert_eq!(validate_token(&unauthorized, "  ").unwrap(), None);
        assert_eq!(unauthorized.request_count(), 1);

        let down = MockHttp::new();
        down.on(API_ROOT, 503, "<html>maintenance</html>");
        let err = validate_token(&down, "tok").unwrap_err();
        assert_eq!(err, LbError::Status(503));
        assert!(err.is_retryable());
    }
}

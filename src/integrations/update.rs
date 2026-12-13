//! Update check (README §16): GitHub's latest release, semantic version
//! comparison and the once-per-24-hours schedule. Notification only — no
//! download or installation (README §3).

use std::cmp::Ordering;
use std::fmt;

use serde_json::Value;

use crate::net::http::{self, Http, NetError, Request};

/// Minimum spacing between automatic checks (24 h).
pub const CHECK_INTERVAL_S: i64 = 24 * 60 * 60;

/// `https://api.github.com/repos/<owner/name>/releases/latest`.
pub fn latest_release_url(repo: &str) -> String {
    format!(
        "https://api.github.com/repos/{}/releases/latest",
        repo.trim().trim_matches('/')
    )
}

/// The fields of a GitHub release that the update notice needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// e.g. `v0.2.0`.
    pub tag_name: String,
    /// Release page opened from the status bar notice.
    pub html_url: String,
}

/// Update check failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    Net(NetError),
    /// Unexpected HTTP status (403/429 when GitHub's rate limit is hit).
    Status(u16),
    /// Unexpected response body.
    Parse(String),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UpdateError::Net(e) => write!(f, "update check: {e}"),
            UpdateError::Status(status) => write!(f, "update check returned HTTP {status}"),
            UpdateError::Parse(msg) => write!(f, "invalid update information: {msg}"),
        }
    }
}

impl std::error::Error for UpdateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            UpdateError::Net(e) => Some(e),
            _ => None,
        }
    }
}

impl From<NetError> for UpdateError {
    fn from(e: NetError) -> Self {
        UpdateError::Net(e)
    }
}

/// Parses a `releases/latest` response.
pub fn parse_release(json: &str) -> Result<Release, UpdateError> {
    let value: Value = serde_json::from_str(json).map_err(|e| UpdateError::Parse(e.to_string()))?;
    let field = |name: &str| {
        value
            .get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let tag_name =
        field("tag_name").ok_or_else(|| UpdateError::Parse("missing tag_name".into()))?;
    let html_url =
        field("html_url").ok_or_else(|| UpdateError::Parse("missing html_url".into()))?;
    Ok(Release { tag_name, html_url })
}

/// Semantic-version comparison of a release tag with the running version:
/// optional leading `v`, `major.minor.patch` with missing parts read as 0,
/// a pre-release (`-beta.2`) ranks below its release (SemVer §11), build
/// metadata (`+…`) is ignored. `false` if either version cannot be parsed.
pub fn is_newer(tag: &str, current: &str) -> bool {
    match (Version::parse(tag), Version::parse(current)) {
        (Some(tag), Some(current)) => tag.cmp(&current) == Ordering::Greater,
        _ => false,
    }
}

/// Fetches the latest release of `repo` (`owner/name`) and returns it when it
/// is newer than `current`. A repository without releases (404) is `None`.
/// GitHub requires a User-Agent (`ua`).
pub fn check(
    http: &dyn Http,
    ua: &str,
    repo: &str,
    current: &str,
) -> Result<Option<Release>, UpdateError> {
    let req = Request::get(latest_release_url(repo))
        .header(
            "User-Agent",
            if ua.trim().is_empty() { "Lorem" } else { ua },
        )
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");
    let resp = http::fetch(http, &req)?;
    if resp.status == 404 {
        return Ok(None);
    }
    if !resp.is_success() {
        return Err(UpdateError::Status(resp.status));
    }
    let release = parse_release(&resp.text())?;
    Ok(is_newer(&release.tag_name, current).then_some(release))
}

/// `true` when an automatic check is due: never checked (≤ 0), at least 24 h
/// since the last check, or the clock went backwards.
pub fn due(last_check_unix: i64, now_unix: i64) -> bool {
    last_check_unix <= 0
        || now_unix < last_check_unix
        || now_unix - last_check_unix >= CHECK_INTERVAL_S
}

#[derive(Debug)]
struct Version {
    core: [u64; 3],
    pre: Vec<String>,
}

impl Version {
    fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let s = s.strip_prefix(['v', 'V']).unwrap_or(s);
        let s = s.split_once('+').map_or(s, |(version, _build)| version);
        let (core_text, pre_text) = match s.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (s, None),
        };
        let mut core = [0u64; 3];
        let mut parts = core_text.split('.');
        for slot in &mut core {
            match parts.next() {
                Some(part) => *slot = parse_number(part)?,
                None => break,
            }
        }
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre_text {
            Some(text) => {
                let ids: Vec<String> = text.split('.').map(str::to_string).collect();
                let valid = ids.iter().all(|id| {
                    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                });
                if !valid {
                    return None;
                }
                ids
            }
            None => Vec::new(),
        };
        Some(Self { core, pre })
    }
}

fn parse_number(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core
            .cmp(&other.core)
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => compare_pre(&self.pre, &other.pre),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Version {}

/// SemVer §11.4: numeric identifiers compare numerically and rank below
/// alphanumeric ones, which compare in ASCII order; a shorter list of equal
/// identifiers ranks lower.
fn compare_pre(a: &[String], b: &[String]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let order = match (parse_number(x), parse_number(y)) {
            (Some(m), Some(n)) => m.cmp(&n),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => x.cmp(y),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    a.len().cmp(&b.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::http::MockHttp;

    const URL: &str = "https://api.github.com/repos/shadesofdeath/lorem/releases/latest";

    #[test]
    fn release_url() {
        assert_eq!(latest_release_url("shadesofdeath/lorem"), URL);
        assert_eq!(latest_release_url(" /shadesofdeath/lorem/ "), URL);
    }

    #[test]
    fn release_parsing() {
        let release = parse_release(
            r#"{"url":"https://api.github.com/x","html_url":"https://github.com/shadesofdeath/lorem/releases/tag/v0.2.0","tag_name":"v0.2.0","name":"0.2.0","draft":false,"prerelease":false,"assets":[]}"#,
        )
        .unwrap();
        assert_eq!(
            release,
            Release {
                tag_name: "v0.2.0".into(),
                html_url: "https://github.com/shadesofdeath/lorem/releases/tag/v0.2.0".into(),
            }
        );
        assert!(matches!(
            parse_release(r#"{"html_url":"x"}"#),
            Err(UpdateError::Parse(_))
        ));
        assert!(matches!(
            parse_release(r#"{"tag_name":"v1","html_url":""}"#),
            Err(UpdateError::Parse(_))
        ));
        assert!(matches!(parse_release("nope"), Err(UpdateError::Parse(_))));
    }

    #[test]
    fn version_comparison() {
        let newer = [
            ("v0.2.0", "0.1.0"),
            ("0.1.1", "0.1.0"),
            ("1", "0.9.9"),
            ("V1.0.1", "1.0"),
            ("0.10.0", "0.9.0"),
            ("1.0.0", "1.0.0-rc.1"),
            ("v2.0.0-alpha", "1.99.99"),
            ("1.0.0+build.5", "1.0.0-beta"),
        ];
        for (tag, current) in newer {
            assert!(
                is_newer(tag, current),
                "{tag} should be newer than {current}"
            );
            assert!(
                !is_newer(current, tag),
                "{current} should not be newer than {tag}"
            );
        }
        let same = [
            ("v0.1.0", "0.1.0"),
            ("0.1", "0.1.0"),
            ("1", "1.0.0"),
            ("1.0.0+5", "1.0.0"),
            (" v1.2.3 ", "1.2.3"),
        ];
        for (tag, current) in same {
            assert!(!is_newer(tag, current), "{tag} vs {current}");
            assert!(!is_newer(current, tag), "{current} vs {tag}");
        }
        let invalid = [
            "",
            "v",
            "latest",
            "1.2.3.4",
            "1..2",
            "1.x",
            "1.0.0-",
            "1.0.0-a..b",
            "-1.0",
            "1.0.0-a_b",
        ];
        for tag in invalid {
            assert!(!is_newer(tag, "0.0.1"), "{tag:?}");
            assert!(!is_newer("9.9.9", tag), "{tag:?}");
        }
    }

    #[test]
    fn semver_precedence_chain() {
        // SemVer §11 example, ascending.
        let chain = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "2.0.0",
            "2.1.0",
            "2.1.1",
        ];
        for pair in chain.windows(2) {
            assert!(is_newer(pair[1], pair[0]), "{} > {}", pair[1], pair[0]);
            assert!(!is_newer(pair[0], pair[1]), "{} < {}", pair[0], pair[1]);
        }
    }

    #[test]
    fn check_reports_only_newer_releases() {
        let body = r#"{"tag_name":"v0.2.0","html_url":"https://github.com/shadesofdeath/lorem/releases/tag/v0.2.0"}"#;
        let mock = MockHttp::new();
        mock.on(URL, 200, body);
        let found = check(&mock, "Lorem/0.1.0", "shadesofdeath/lorem", "0.1.0").unwrap();
        assert_eq!(found.map(|r| r.tag_name), Some("v0.2.0".to_string()));
        assert_eq!(
            check(&mock, "Lorem/0.2.0", "shadesofdeath/lorem", "0.2.0").unwrap(),
            None
        );
        let req = &mock.requests()[0];
        assert_eq!(req.url, URL);
        assert_eq!(req.header_value("User-Agent"), Some("Lorem/0.1.0"));
        assert_eq!(
            req.header_value("Accept"),
            Some("application/vnd.github+json")
        );

        check(&mock, "", "shadesofdeath/lorem", "0.1.0").unwrap();
        assert_eq!(mock.requests()[2].header_value("user-agent"), Some("Lorem"));
    }

    #[test]
    fn check_errors_and_missing_releases() {
        let mock = MockHttp::new();
        mock.on(URL, 404, r#"{"message":"Not Found"}"#);
        assert_eq!(
            check(&mock, "Lorem/0.1.0", "shadesofdeath/lorem", "0.1.0").unwrap(),
            None
        );

        let mock = MockHttp::new();
        mock.on(URL, 403, r#"{"message":"API rate limit exceeded"}"#);
        assert_eq!(
            check(&mock, "UA", "shadesofdeath/lorem", "0.1.0").unwrap_err(),
            UpdateError::Status(403)
        );

        let mock = MockHttp::new();
        mock.on_error(URL, NetError::Timeout);
        let err = check(&mock, "UA", "shadesofdeath/lorem", "0.1.0").unwrap_err();
        assert_eq!(err.to_string(), "update check: request timed out");

        let mock = MockHttp::new();
        mock.on(URL, 200, "{}");
        assert!(matches!(
            check(&mock, "UA", "shadesofdeath/lorem", "0.1.0"),
            Err(UpdateError::Parse(_))
        ));
    }

    #[test]
    fn schedule() {
        let now = 1_765_000_000;
        assert!(due(0, now));
        assert!(due(-5, now));
        assert!(!due(now - 1, now));
        assert!(!due(now - CHECK_INTERVAL_S + 1, now));
        assert!(due(now - CHECK_INTERVAL_S, now));
        assert!(due(now - 10 * CHECK_INTERVAL_S, now));
        assert!(due(now + 3600, now));
        assert!(!due(now, now));
    }
}

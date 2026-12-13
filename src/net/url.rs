//! Minimal URL helpers for the HTTP clients: percent-encoding, query strings,
//! splitting a URL for WinHTTP and RFC 3986 reference resolution.

/// Percent-encodes `s` (RFC 3986): unreserved characters `A–Z a–z 0–9 - . _ ~`
/// are kept, every other byte of the UTF-8 encoding becomes `%XX` (upper-case
/// hex; a space is `%20`, never `+`).
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            push_percent(&mut out, b);
        }
    }
    out
}

/// `key=value` pairs joined with `&`, keys and values [`encode`]d:
/// `[("a", "1"), ("b", "x y")]` → `a=1&b=x%20y`. Also valid as an
/// `application/x-www-form-urlencoded` body.
pub fn query(pairs: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (i, (key, value)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        out.push_str(&encode(key));
        out.push('=');
        out.push_str(&encode(value));
    }
    out
}

/// The pieces of an `http`/`https` URL that WinHTTP needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlParts {
    pub https: bool,
    /// Lower-case host name or IPv4 address.
    pub host: String,
    /// Explicit port, else 80/443.
    pub port: u16,
    /// Path plus query, always starting with `/`; fragment removed; spaces,
    /// control and non-ASCII characters percent-encoded.
    pub path_and_query: String,
}

/// Splits an absolute `http://` or `https://` URL (scheme case-insensitive).
/// User info (`user:pass@`) is ignored. Returns `None` for other schemes,
/// an empty or invalid host, an IPv6 literal or an invalid port.
pub fn parse(url: &str) -> Option<UrlParts> {
    let url = url.trim();
    let (https, rest) = if let Some(rest) = strip_prefix_ci(url, "https://") {
        (true, rest)
    } else {
        (false, strip_prefix_ci(url, "http://")?)
    };
    let (authority, tail) =
        rest.split_at_checked(rest.find(['/', '?', '#']).unwrap_or(rest.len()))?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if host_port.starts_with('[') {
        return None;
    }
    let default_port = if https { 443 } else { 80 };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((host, "")) => (host, default_port),
        Some((host, port)) => {
            if !port.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (host, port.parse::<u16>().ok().filter(|p| *p != 0)?)
        }
        None => (host_port, default_port),
    };
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
    {
        return None;
    }
    let tail = strip_fragment(tail);
    let path_and_query = if tail.starts_with('/') {
        escape_target(tail)
    } else {
        format!("/{}", escape_target(tail))
    };
    Some(UrlParts {
        https,
        host: host.to_ascii_lowercase(),
        port,
        path_and_query,
    })
}

/// Resolves `path` against `base` (RFC 3986 §5.2, including dot-segment
/// removal). An absolute `path` (`scheme:…`) is returned unchanged,
/// `//host/x` keeps the base scheme, `/x` keeps the base origin, `x` is
/// relative to the base directory and `?q` / `#f` replace only those parts.
/// So `join("https://de1.api.radio-browser.info", "/json/servers")` and
/// `join("http://host/radio/list.pls", "stream.mp3")` do what one expects.
/// If `base` has no `scheme://`, the two are concatenated with one `/`.
pub fn join(base: &str, path: &str) -> String {
    let base = base.trim();
    let path = path.trim();
    if has_scheme(path) {
        return path.to_string();
    }
    let Some(sep) = base
        .find("://")
        .filter(|&i| has_scheme(base.get(..=i).unwrap_or("")))
    else {
        if path.is_empty() {
            return base.to_string();
        }
        return format!(
            "{}/{}",
            base.trim_end_matches('/'),
            path.trim_start_matches('/')
        );
    };
    let (scheme, rest) = base.split_at_checked(sep).unwrap_or((base, ""));
    let rest = rest.get(3..).unwrap_or("");
    if let Some(network_path) = path.strip_prefix("//") {
        return format!("{scheme}://{network_path}");
    }
    let (authority, tail) = rest
        .split_at_checked(rest.find(['/', '?', '#']).unwrap_or(rest.len()))
        .unwrap_or((rest, ""));
    let tail = strip_fragment(tail);
    let (base_path, base_query) = match tail.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (tail, None),
    };
    let origin = format!("{scheme}://{authority}");
    let base_with_query = match base_query {
        Some(q) => format!("{origin}{base_path}?{q}"),
        None => format!("{origin}{base_path}"),
    };
    if path.is_empty() {
        return base_with_query;
    }
    if path.starts_with('#') {
        return format!("{base_with_query}{path}");
    }
    if path.starts_with('?') {
        return format!("{origin}{base_path}{path}");
    }
    let merged = if path.starts_with('/') {
        path.to_string()
    } else {
        let dir = base_path
            .rfind('/')
            .and_then(|i| base_path.get(..=i))
            .unwrap_or("/");
        format!("{dir}{path}")
    };
    let (merged_path, suffix) = merged
        .split_at_checked(merged.find(['?', '#']).unwrap_or(merged.len()))
        .unwrap_or((merged.as_str(), ""));
    format!("{origin}{}{suffix}", remove_dot_segments(merged_path))
}

/// `true` if `s` starts with an RFC 3986 scheme followed by `:` (`http:`, `mms:`, …).
fn has_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once(':') else {
        return false;
    };
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        s.get(prefix.len()..)
    } else {
        None
    }
}

fn strip_fragment(s: &str) -> &str {
    s.split_once('#').map_or(s, |(before, _)| before)
}

/// RFC 3986 §5.2.4 for an absolute path (one starting with `/`).
fn remove_dot_segments(path: &str) -> String {
    let mut stack: Vec<&str> = Vec::new();
    let mut ends_in_dir = false;
    for segment in path.split('/').skip(1) {
        match segment {
            "." => ends_in_dir = true,
            ".." => {
                stack.pop();
                ends_in_dir = true;
            }
            _ => {
                stack.push(segment);
                ends_in_dir = false;
            }
        }
    }
    let mut out = String::with_capacity(path.len());
    out.push('/');
    out.push_str(&stack.join("/"));
    if ends_in_dir && !stack.is_empty() {
        out.push('/');
    }
    out
}

/// Percent-encodes bytes that may not appear raw in a request target
/// (controls, space, non-ASCII and `"<>\^`{|}`); existing `%XX` stay as they are.
fn escape_target(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b <= b' '
            || b >= 0x7F
            || matches!(
                b,
                b'"' | b'<' | b'>' | b'\\' | b'^' | b'`' | b'{' | b'|' | b'}'
            )
        {
            push_percent(&mut out, b);
        } else {
            out.push(char::from(b));
        }
    }
    out
}

fn push_percent(out: &mut String, b: u8) {
    out.push('%');
    out.push(hex_digit(b >> 4));
    out.push(hex_digit(b & 0x0F));
}

fn hex_digit(n: u8) -> char {
    match n {
        0..=9 => char::from(b'0' + n),
        10..=15 => char::from(b'A' + (n - 10)),
        _ => '0',
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_keeps_unreserved_only() {
        assert_eq!(encode(""), "");
        assert_eq!(encode("AZaz09-._~"), "AZaz09-._~");
        assert_eq!(encode("a b"), "a%20b");
        assert_eq!(encode("a+b&c=d/e?f#g"), "a%2Bb%26c%3Dd%2Fe%3Ff%23g");
        assert_eq!(encode("\"quoted\":x"), "%22quoted%22%3Ax");
        assert_eq!(encode("ç"), "%C3%A7");
        assert_eq!(encode("İı"), "%C4%B0%C4%B1");
        assert_eq!(encode("🎵"), "%F0%9F%8E%B5");
        assert_eq!(encode("100%"), "100%25");
    }

    #[test]
    fn query_joins_encoded_pairs() {
        assert_eq!(query(&[]), "");
        assert_eq!(query(&[("a", "1"), ("b", "x y")]), "a=1&b=x%20y");
        assert_eq!(query(&[("k&", "=v"), ("e", "")]), "k%26=%3Dv&e=");
    }

    fn parts(https: bool, host: &str, port: u16, path: &str) -> Option<UrlParts> {
        Some(UrlParts {
            https,
            host: host.into(),
            port,
            path_and_query: path.into(),
        })
    }

    #[test]
    fn parse_valid_urls() {
        assert_eq!(
            parse("https://lrclib.net/api/get?x=1&y=%20"),
            parts(true, "lrclib.net", 443, "/api/get?x=1&y=%20")
        );
        assert_eq!(
            parse("http://Example.COM:8000"),
            parts(false, "example.com", 8000, "/")
        );
        assert_eq!(parse("HTTPS://host"), parts(true, "host", 443, "/"));
        assert_eq!(parse("http://host?x=1"), parts(false, "host", 80, "/?x=1"));
        assert_eq!(parse("http://host/a#frag"), parts(false, "host", 80, "/a"));
        assert_eq!(parse("http://host:/x"), parts(false, "host", 80, "/x"));
        assert_eq!(
            parse("http://user:pw@host:81/x"),
            parts(false, "host", 81, "/x")
        );
        assert_eq!(
            parse("  http://10.0.0.1/s  "),
            parts(false, "10.0.0.1", 80, "/s")
        );
        assert_eq!(
            parse("http://h/a b/ç"),
            parts(false, "h", 80, "/a%20b/%C3%A7")
        );
        assert_eq!(
            parse("http://h/{x}|\"y\""),
            parts(false, "h", 80, "/%7Bx%7D%7C%22y%22")
        );
    }

    #[test]
    fn parse_rejects_invalid_urls() {
        for url in [
            "",
            "notaurl",
            "ftp://host/",
            "https://",
            "https:///path",
            "https://:80/",
            "https://host:99999/",
            "https://host:0/",
            "https://host:abc/",
            "https://host:+80/",
            "https://[::1]:80/",
            "https://bad host/",
            "https://hö.st/",
        ] {
            assert_eq!(parse(url), None, "{url}");
        }
    }

    #[test]
    fn join_practical_cases() {
        assert_eq!(
            join("https://de1.api.radio-browser.info", "/json/servers"),
            "https://de1.api.radio-browser.info/json/servers"
        );
        assert_eq!(
            join("https://lrclib.net/", "/api/get?a=1"),
            "https://lrclib.net/api/get?a=1"
        );
        assert_eq!(
            join("https://lrclib.net", "api/search"),
            "https://lrclib.net/api/search"
        );
        assert_eq!(
            join("http://radio.test/lists/station.pls?id=3", "stream.mp3"),
            "http://radio.test/lists/stream.mp3"
        );
        assert_eq!(
            join("http://radio.test/lists/station.pls", "../live/aac"),
            "http://radio.test/live/aac"
        );
        assert_eq!(
            join("http://radio.test/x.m3u", "https://cdn.test/s"),
            "https://cdn.test/s"
        );
        assert_eq!(
            join("https://radio.test/x.m3u", "//cdn.test/s"),
            "https://cdn.test/s"
        );
        assert_eq!(join("mms-base", "x"), "mms-base/x");
        assert_eq!(join("srv/", "/x"), "srv/x");
        assert_eq!(join("srv", ""), "srv");
    }

    #[test]
    fn join_rfc3986_examples() {
        let base = "http://a/b/c/d;p?q";
        let cases = [
            ("g:h", "g:h"),
            ("g", "http://a/b/c/g"),
            ("./g", "http://a/b/c/g"),
            ("g/", "http://a/b/c/g/"),
            ("/g", "http://a/g"),
            ("//g", "http://g"),
            ("?y", "http://a/b/c/d;p?y"),
            ("g?y", "http://a/b/c/g?y"),
            ("#s", "http://a/b/c/d;p?q#s"),
            ("g#s", "http://a/b/c/g#s"),
            ("g?y#s", "http://a/b/c/g?y#s"),
            (";x", "http://a/b/c/;x"),
            ("g;x", "http://a/b/c/g;x"),
            ("g;x?y#s", "http://a/b/c/g;x?y#s"),
            ("", "http://a/b/c/d;p?q"),
            (".", "http://a/b/c/"),
            ("./", "http://a/b/c/"),
            ("..", "http://a/b/"),
            ("../", "http://a/b/"),
            ("../g", "http://a/b/g"),
            ("../..", "http://a/"),
            ("../../", "http://a/"),
            ("../../g", "http://a/g"),
            ("../../../g", "http://a/g"),
            ("../../../../g", "http://a/g"),
            ("/./g", "http://a/g"),
            ("/../g", "http://a/g"),
            ("g.", "http://a/b/c/g."),
            (".g", "http://a/b/c/.g"),
            ("g..", "http://a/b/c/g.."),
            ("..g", "http://a/b/c/..g"),
            ("./../g", "http://a/b/g"),
            ("./g/.", "http://a/b/c/g/"),
            ("g/./h", "http://a/b/c/g/h"),
            ("g/../h", "http://a/b/c/h"),
            ("g;x=1/./y", "http://a/b/c/g;x=1/y"),
            ("g;x=1/../y", "http://a/b/c/y"),
            ("g?y/./x", "http://a/b/c/g?y/./x"),
            ("g?y/../x", "http://a/b/c/g?y/../x"),
            ("g#s/./x", "http://a/b/c/g#s/./x"),
            ("g#s/../x", "http://a/b/c/g#s/../x"),
        ];
        for (reference, expected) in cases {
            assert_eq!(join(base, reference), expected, "reference {reference:?}");
        }
    }
}

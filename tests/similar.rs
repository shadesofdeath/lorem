//! Similar artists for the "similar artists" radio (`integrations::similar`): Last.fm
//! `artist.getSimilar` with realistic responses and error bodies, the API key rules,
//! request pacing, matching Last.fm's names against the library, and the offline
//! ranking by genre, era and plays. No network: `MockHttp` only.

use std::sync::Arc;
use std::time::Duration;

use lorem::integrations::similar::{
    self, ArtistProfile, SimilarArtist, SimilarError, DEFAULT_LIMIT, MAX_LIMIT,
};
use lorem::library::track::TrackInfo;
use lorem::net::http::{MockHttp, NetError};
use lorem::net::limit::{ManualClock, RateLimiter};

const KEY: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f0";
const ROOT: &str = "https://ws.audioscrobbler.com/2.0/?method=artist.getsimilar";

/// `artist.getSimilar` for "Northern Static": `match` as strings and as a number,
/// empty and missing `mbid`s, a repeated name ("The Lantern Keepers" / "Lantern
/// Keepers"), an entry without a name and a name with diacritics.
const SIMILAR: &str = r##"{"similarartists":{"artist":[
  {"name":"Halvard Trio","mbid":"6e8a0c2d-4f1b-4d3e-a5c7-1b3d5f7a9c06","match":"1","url":"https://www.last.fm/music/Halvard+Trio",
   "image":[{"#text":"","size":"small"},{"#text":"","size":"medium"},{"#text":"","size":"large"},{"#text":"","size":"extralarge"},{"#text":"","size":"mega"},{"#text":"","size":""}],"streamable":"0"},
  {"name":"Mara Velden","mbid":"9a1c3e5f-7b2d-4f6a-8c0e-3b5d7f9a1c2e","match":"0.857727","url":"https://www.last.fm/music/Mara+Velden",
   "image":[{"#text":"","size":"small"},{"#text":"","size":"medium"}],"streamable":"0"},
  {"name":"Ilse Corva","mbid":"","match":"0.61","url":"https://www.last.fm/music/Ilse+Corva","image":[],"streamable":"0"},
  {"name":"The Lantern Keepers","match":0.402,"url":"https://www.last.fm/music/The+Lantern+Keepers","streamable":"0"},
  {"name":"Lantern Keepers","mbid":"","match":"0.33","url":"https://www.last.fm/music/Lantern+Keepers","streamable":"0"},
  {"name":"","match":"0.2","url":"https://www.last.fm/music/"},
  {"name":"Søren Ålund","mbid":"3a5c7e9b-1d2f-4a6c-8e0b-2d4f6a8c0e1a","match":"0.12","url":"https://www.last.fm/music/S%C3%B8ren+%C3%85lund","streamable":"0"}
],"@attr":{"artist":"Northern Static"}}}"##;

/// One result comes as an object, not a list (Last.fm's XML-to-JSON conversion).
const SINGLE_RESULT: &str = r##"{"similarartists":{"artist":{"name":"Halvard Trio","mbid":"","match":"1","url":"https://www.last.fm/music/Halvard+Trio","image":[{"#text":"","size":"small"}],"streamable":"0"},"@attr":{"artist":"Ilse Corva"}}}"##;

const NO_RESULTS: &str = r##"{"similarartists":{"artist":[],"@attr":{"artist":"Mara Velden"}}}"##;
const NO_LIST: &str = r##"{"similarartists":{"#text":"\n","@attr":{"artist":"Mara Velden"}}}"##;
const NOT_FOUND: &str =
    r#"{"error":6,"message":"The artist you supplied could not be found","links":[]}"#;
const BAD_KEY: &str = r#"{"error":10,"message":"Invalid API key - You must be granted a valid key by last.fm","links":[]}"#;
const RATE_LIMIT: &str = r#"{"error":29,"message":"Rate Limit Exceeded","links":[]}"#;
const BACKEND: &str = r#"{"message":"Operation failed - Most likely the backend service failed. Please try again.","error":"8","links":[]}"#;

/// Response headers of a mocked reply.
type Headers = &'static [(&'static str, &'static str)];

fn artist(name: &str, match_score: f32, mbid: Option<&str>) -> SimilarArtist {
    SimilarArtist {
        name: name.into(),
        match_score,
        mbid: mbid.map(str::to_string),
    }
}

fn expected_similar() -> Vec<SimilarArtist> {
    vec![
        artist(
            "Halvard Trio",
            1.0,
            Some("6e8a0c2d-4f1b-4d3e-a5c7-1b3d5f7a9c06"),
        ),
        artist(
            "Mara Velden",
            0.857727,
            Some("9a1c3e5f-7b2d-4f6a-8c0e-3b5d7f9a1c2e"),
        ),
        artist("Ilse Corva", 0.61, None),
        artist("The Lantern Keepers", 0.402, None),
        artist(
            "Søren Ålund",
            0.12,
            Some("3a5c7e9b-1d2f-4a6c-8e0b-2d4f6a8c0e1a"),
        ),
    ]
}

// -- Last.fm -------------------------------------------------------------------------

#[test]
fn get_similar_sends_only_artist_and_key() {
    let mock = MockHttp::new();
    mock.on(ROOT, 200, SIMILAR);
    let found = similar::get_similar(&mock, KEY, " Northern Static ", 0).expect("similar");
    assert_eq!(found, expected_similar());
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(
        reqs[0].url,
        format!(
            "https://ws.audioscrobbler.com/2.0/?method=artist.getsimilar&artist=Northern%20Static&api_key={KEY}&format=json&limit=50&autocorrect=1"
        )
    );
    assert_eq!(
        reqs[0].header_value("User-Agent"),
        Some(lorem::build_info::user_agent().as_str())
    );
    // Unsigned: no secret, no session.
    assert!(!reqs[0].url.contains("api_sig") && !reqs[0].url.contains("sk="));

    // Limits: 0 is the default, larger ones are capped.
    similar::get_similar(&mock, KEY, "Northern Static", 500).expect("similar");
    similar::get_similar(&mock, KEY, "Corva & Co", 7).expect("similar");
    let urls: Vec<String> = mock.requests().into_iter().map(|r| r.url).collect();
    assert!(
        urls[1].contains(&format!("&limit={MAX_LIMIT}&")),
        "{}",
        urls[1]
    );
    assert!(urls[2].contains("artist=Corva%20%26%20Co&"), "{}", urls[2]);
    assert!(urls[2].contains("&limit=7&"), "{}", urls[2]);
    assert_eq!(DEFAULT_LIMIT, 50);
}

#[test]
fn response_shapes() {
    assert_eq!(similar::parse_similar(SIMILAR), Ok(expected_similar()));
    assert_eq!(
        similar::parse_similar(SINGLE_RESULT),
        Ok(vec![artist("Halvard Trio", 1.0, None)])
    );
    assert_eq!(similar::parse_similar(NO_RESULTS), Ok(vec![]));
    assert_eq!(similar::parse_similar(NO_LIST), Ok(vec![]));
    assert!(matches!(
        similar::parse_similar(r#"{"topartists":{}}"#),
        Err(SimilarError::Parse(_))
    ));
    assert!(matches!(
        similar::parse_similar("<html>"),
        Err(SimilarError::Parse(_))
    ));
    assert_eq!(
        similar::parse_similar(NOT_FOUND),
        Err(SimilarError::ArtistNotFound(
            "The artist you supplied could not be found".into()
        ))
    );
}

#[test]
fn errors() {
    let api = |code: u32, message: &str| SimilarError::Api {
        code,
        message: message.into(),
    };
    let cases: [(u16, Headers, &str, SimilarError); 9] = [
        (
            200,
            &[],
            NOT_FOUND,
            SimilarError::ArtistNotFound("The artist you supplied could not be found".into()),
        ),
        (
            404,
            &[],
            NOT_FOUND,
            SimilarError::ArtistNotFound("The artist you supplied could not be found".into()),
        ),
        (
            403,
            &[],
            BAD_KEY,
            api(
                10,
                "Invalid API key - You must be granted a valid key by last.fm",
            ),
        ),
        (429, &[], RATE_LIMIT, api(29, "Rate Limit Exceeded")),
        (
            500,
            &[],
            BACKEND,
            api(
                8,
                "Operation failed - Most likely the backend service failed. Please try again.",
            ),
        ),
        (
            429,
            &[("Retry-After", "12")],
            "",
            SimilarError::RateLimited { retry_after_s: 12 },
        ),
        (
            429,
            &[],
            "",
            SimilarError::RateLimited { retry_after_s: 60 },
        ),
        (
            502,
            &[],
            "<html><body>Bad Gateway</body></html>",
            SimilarError::Status(502),
        ),
        (403, &[], "", SimilarError::Status(403)),
    ];
    for (status, headers, body, want) in cases {
        let mock = MockHttp::new();
        mock.on_with_headers(ROOT, status, headers, body.as_bytes());
        let got = similar::get_similar(&mock, KEY, "Northern Static", 0);
        assert_eq!(got, Err(want), "{status} {body}");
    }

    // Retry and authentication hints.
    assert!(!SimilarError::ArtistNotFound(String::new()).is_retryable());
    assert!(api(10, "").is_auth() && !api(10, "").is_retryable());
    assert!(api(29, "").is_retryable() && !api(29, "").is_auth());
    assert!(api(8, "").is_retryable());
    assert!(SimilarError::RateLimited { retry_after_s: 12 }.is_retryable());
    assert!(SimilarError::Status(502).is_retryable());
    assert!(!SimilarError::Status(403).is_retryable());
    assert_eq!(
        api(29, "Rate Limit Exceeded").to_string(),
        "Last.fm error 29: Rate Limit Exceeded"
    );

    // A maintenance page with status 200 is not JSON.
    let mock = MockHttp::new();
    mock.on(ROOT, 200, "<html><body>Down for maintenance</body></html>");
    let err = similar::get_similar(&mock, KEY, "Northern Static", 0).expect_err("malformed");
    assert!(matches!(err, SimilarError::Parse(_)), "{err:?}");

    // Transport failure.
    let mock = MockHttp::new();
    mock.on_error(ROOT, NetError::Timeout);
    assert_eq!(
        similar::get_similar(&mock, KEY, "Northern Static", 0),
        Err(SimilarError::Net(NetError::Timeout))
    );
}

#[test]
fn no_key_or_no_artist_sends_nothing() {
    let mock = MockHttp::new();
    mock.on(ROOT, 200, SIMILAR);
    assert_eq!(
        similar::get_similar(&mock, "  ", "Northern Static", 0),
        Err(SimilarError::NoApiKey)
    );
    assert!(SimilarError::NoApiKey.is_auth());
    assert_eq!(similar::get_similar(&mock, KEY, " ", 0), Ok(vec![]));
    assert_eq!(mock.request_count(), 0);

    // A configured key wins over the built-in one.
    assert_eq!(similar::api_key(" mykey ").as_deref(), Some("mykey"));
    assert_eq!(
        similar::api_key("").as_deref(),
        option_env!("LOREM_LASTFM_KEY")
            .map(str::trim)
            .filter(|k| !k.is_empty())
    );
}

#[test]
fn requests_are_paced() {
    let clock = Arc::new(ManualClock::new());
    let limiter = RateLimiter::with_clock(Duration::ZERO, clock.clone());
    let mock = MockHttp::new();
    mock.on(ROOT, 200, SIMILAR);
    let http = similar::limited(&mock, &limiter);
    for _ in 0..3 {
        similar::get_similar(&http, KEY, "Northern Static", 0).expect("similar");
    }
    let step = Duration::from_millis(similar::MIN_INTERVAL_MS);
    assert_eq!(clock.sleeps(), [step, step]);

    // The limiter's own refusal comes back as a rate limit, without a request.
    let busy = MockHttp::new();
    busy.on_with_headers(ROOT, 429, &[("Retry-After", "40")], b"");
    let http = similar::limited(&busy, &limiter);
    clock.advance(Duration::from_secs(1));
    let limited = Err(SimilarError::RateLimited { retry_after_s: 40 });
    assert_eq!(
        similar::get_similar(&http, KEY, "Northern Static", 0),
        limited
    );
    assert_eq!(
        similar::get_similar(&http, KEY, "Northern Static", 0),
        limited
    );
    assert_eq!(busy.request_count(), 1);
}

#[test]
fn library_matching() {
    let library: Vec<String> = [
        "Northern Static",
        "mara velden",
        "Lantern Keepers, The",
        "SØREN ALUND",
        "Halvard Trio",
        "Halvard Trio",
        "",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(
        similar::match_library(&expected_similar(), &library),
        [(4, 1.0), (1, 0.857727), (2, 0.402), (3, 0.12)]
    );
    assert!(similar::match_library(&[], &library).is_empty());
    assert!(similar::match_library(&expected_similar(), &[]).is_empty());
}

// -- Offline ranking -----------------------------------------------------------------

fn profile(name: &str, genres: &[&str], years: Option<(i32, i32)>, plays: u64) -> ArtistProfile {
    ArtistProfile {
        name: name.into(),
        genres: genres.iter().map(|g| g.to_string()).collect(),
        years,
        play_count: plays,
    }
}

#[test]
fn rank_local_formula() {
    let seed = profile(
        "Northern Static",
        &["Shoegaze; Dream Pop"],
        Some((2009, 2019)),
        120,
    );
    let candidates = [
        profile(
            "Mara Velden",
            &["Dream Pop", "Indie Pop"],
            Some((2012, 2020)),
            40,
        ),
        profile("Halvard Trio", &["Jazz"], Some((1995, 2001)), 300),
        profile("northern static", &["Shoegaze"], Some((2009, 2019)), 1_000),
        profile("Ilse Corva", &["shoegaze", "noise pop"], None, 0),
        profile("  ", &["Shoegaze"], None, 9),
        profile("The Lantern Keepers", &[], Some((1971, 1979)), 5),
    ];
    let ranked = similar::rank_local(&seed, &candidates);
    // The seed itself (index 2) and the blank name (4) are left out; the most
    // played ranked candidate (300 plays) sets the popularity scale.
    let plays = |n: f64| (n.ln_1p() / 300f64.ln_1p()) as f32;
    let score = |genre: f32, era: f32, pop: f32| 0.6 * genre + 0.3 * era + 0.1 * pop;
    // Seed tokens {shoegaze, dream, pop, dreampop}.
    let want = [
        // {dream, pop, dreampop, indie, indiepop}: 3 of 6; overlapping years.
        (0, score(3.0 / 6.0, 1.0, plays(40.0))),
        // {shoegaze, noise, pop, noisepop}: 2 of 6; unknown years; no plays.
        (3, score(2.0 / 6.0, 0.5, 0.0)),
        // No common genre; 8 years apart.
        (1, score(0.0, 0.6, 1.0)),
        // No genre; 30 years apart.
        (5, score(0.0, 0.0, plays(5.0))),
    ];
    assert_eq!(ranked.len(), want.len(), "{ranked:?}");
    for ((index, got), (want_index, want_score)) in ranked.iter().zip(want) {
        assert_eq!(*index, want_index, "{ranked:?}");
        assert!(
            (got - want_score).abs() < 1e-5,
            "{index}: {got} vs {want_score}"
        );
    }

    // Ties keep the candidates' order; nobody played: no popularity part.
    let twins = [
        profile("A", &["Rock"], None, 0),
        profile("B", &["rock"], None, 0),
    ];
    let ranked = similar::rank_local(&profile("C", &["ROCK"], None, 0), &twins);
    assert_eq!(ranked.len(), 2);
    assert_eq!((ranked[0].0, ranked[1].0), (0, 1));
    assert!((ranked[0].1 - (0.6 + 0.15)).abs() < 1e-5);
    assert!(similar::rank_local(&seed, &[]).is_empty());
}

#[test]
fn profiles_from_library_tracks() {
    let track = |genre: &str, date: &str, plays: u32| TrackInfo {
        artist: "Northern Static".into(),
        genre: genre.into(),
        date: date.into(),
        play_count: plays,
        ..TrackInfo::default()
    };
    let tracks = [
        track("Shoegaze; Dream Pop", "2009-03-16", 10),
        track("shoegaze; dream pop", "2019", 5),
        track("", "", 0),
        track("Noise Pop", "16/03/2014", 2),
    ];
    assert_eq!(
        ArtistProfile::from_tracks("Northern Static", &tracks),
        profile(
            "Northern Static",
            &["Shoegaze; Dream Pop", "Noise Pop"],
            Some((2009, 2019)),
            17,
        )
    );
    assert_eq!(
        ArtistProfile::from_tracks("Nobody", &Vec::<TrackInfo>::new()),
        profile("Nobody", &[], None, 0)
    );
}

//! Faz 29 preparation: smart shuffle (spacing of artists and albums, weighting,
//! determinism, degenerate lists, speed on 150,000 tracks), the one-at-a-time pick
//! and the similar-artist radio queue (pure: no network).

use lorem::integrations::similar::{
    match_library, radio_artists, radio_queue, similar_keys, RadioOptions, RadioSeed, SimilarArtist,
};
use lorem::library::track::TrackInfo;
use lorem::playlist::smart_shuffle::{
    self, album_key, artist_key, pick_next, shuffle, shuffle_weighted, weight, Candidate, Options,
    Weights,
};
use std::collections::{HashMap, HashSet};
use std::time::Instant;

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;

fn cand(id: i64, artist: u64, album: u64) -> Candidate {
    Candidate {
        id,
        artist,
        album,
        play_count: 3,
        last_played: NOW - 400 * DAY,
        duration_ms: 200_000,
        ..Candidate::default()
    }
}

/// `artists` artists with `albums` albums of `tracks` tracks each, artist by artist.
fn library(artists: u64, albums: u64, tracks: u64) -> Vec<Candidate> {
    let mut out = Vec::new();
    for a in 1..=artists {
        for b in 1..=albums {
            for _ in 0..tracks {
                out.push(cand(out.len() as i64, a, a * 1_000 + b));
            }
        }
    }
    out
}

fn opts(gap: usize) -> Options {
    Options {
        artist_gap: gap,
        album_apart: true,
        now: NOW,
        weights: Weights::default(),
    }
}

fn is_permutation(order: &[usize], n: usize) -> bool {
    let mut seen = vec![false; n];
    order.len() == n
        && order
            .iter()
            .all(|&i| i < n && !std::mem::replace(&mut seen[i], true))
}

/// Pairs of one key closer than `gap + 1` positions (fewer than `gap` others between).
fn too_close(order: &[usize], key: impl Fn(usize) -> u64, gap: usize) -> usize {
    let mut last: HashMap<u64, usize> = HashMap::new();
    let mut close = 0;
    for (pos, &i) in order.iter().enumerate() {
        let k = key(i);
        if k == 0 {
            continue;
        }
        if let Some(prev) = last.insert(k, pos) {
            if pos - prev <= gap {
                close += 1;
            }
        }
    }
    close
}

// -- Shuffle: order and spacing ---------------------------------------------------------

#[test]
fn orders_are_deterministic_permutations() {
    let cands = library(20, 2, 5);
    let a = shuffle(&cands, &opts(3), 7);
    assert!(is_permutation(&a, cands.len()));
    assert_eq!(a, shuffle(&cands, &opts(3), 7));
    assert_ne!(a, shuffle(&cands, &opts(3), 8));
    assert!(shuffle(&[], &opts(3), 1).is_empty());
    assert_eq!(shuffle(&cands[..1], &opts(3), 1), [0]);
}

#[test]
fn artists_are_kept_apart() {
    // 20 artists of 10 tracks: three others between two tracks of one artist.
    let cands = library(20, 2, 5);
    let mut close = 0;
    for seed in 0..200 {
        let order = shuffle(&cands, &opts(3), seed);
        assert!(is_permutation(&order, cands.len()));
        close += too_close(&order, |i| cands[i].artist, 3);
    }
    assert_eq!(close, 0, "artist pairs closer than the gap in 200 orders");
    // Many small artists, a long gap.
    let many = library(300, 1, 4);
    for seed in 0..20 {
        let order = shuffle(&many, &opts(10), seed);
        assert_eq!(too_close(&order, |i| many[i].artist, 10), 0);
    }
}

#[test]
fn a_dominant_artist_gets_the_largest_gap_it_can_have() {
    // 40 of 100 tracks by one artist: at most one other track fits between two of
    // them on average (60 / 39 = 1), so it gets gap 1; the others keep gap 3.
    let mut cands = library(1, 4, 10);
    for a in 2..=31 {
        cands.extend((0..2).map(|_| cand(0, a, a * 1_000)));
    }
    let n = cands.len();
    assert_eq!(n, 100);
    let mut big = 0;
    let mut others = 0;
    for seed in 0..200 {
        let order = shuffle(&cands, &opts(3), seed);
        assert!(is_permutation(&order, n));
        big += too_close(&order, |i| u64::from(cands[i].artist == 1), 1);
        others += too_close(
            &order,
            |i| {
                if cands[i].artist == 1 {
                    0
                } else {
                    cands[i].artist
                }
            },
            3,
        );
    }
    assert_eq!(
        big, 0,
        "the dominant artist's tracks never follow each other"
    );
    assert_eq!(others, 0);
    // 4 of 10: the only fitting order puts them at 0, 3, 6, 9.
    let mut tight = vec![
        cand(0, 1, 11),
        cand(1, 1, 12),
        cand(2, 1, 13),
        cand(3, 1, 14),
    ];
    tight.extend((4..10).map(|i| cand(i, i as u64 + 10, 0)));
    for seed in 0..50 {
        let order = shuffle(&tight, &opts(3), seed);
        let places: Vec<usize> = (0..10).filter(|&p| tight[order[p]].artist == 1).collect();
        assert_eq!(places, [0, 3, 6, 9], "seed {seed}");
    }
}

#[test]
fn albums_do_not_follow_each_other() {
    // One artist, five albums of six: albums take the artists' place.
    let cands = library(1, 5, 6);
    for seed in 0..100 {
        let order = shuffle(&cands, &opts(3), seed);
        assert!(is_permutation(&order, cands.len()));
        assert_eq!(too_close(&order, |i| cands[i].album, 3), 0, "seed {seed}");
    }
    // A compilation: ten artists on one album, and ten artists' own albums.
    let mut comp: Vec<Candidate> = (1..=10).map(|a| cand(a as i64, a, 999)).collect();
    comp.extend((11..=20).map(|a| cand(a as i64, a, a * 1_000)));
    let mut follows = 0;
    for seed in 0..200 {
        let order = shuffle(&comp, &opts(1), seed);
        follows += too_close(&order, |i| comp[i].album, 1);
    }
    assert!(
        follows <= 10,
        "{follows} compilation tracks in a row in 200 orders"
    );
    // Without the album rule they follow each other often.
    let free = Options {
        album_apart: false,
        ..opts(1)
    };
    let loose: usize = (0..200)
        .map(|seed| too_close(&shuffle(&comp, &free, seed), |i| comp[i].album, 1))
        .sum();
    assert!(loose > 200, "{loose}");
}

#[test]
fn an_artist_with_most_tracks_still_varies_its_albums() {
    // 90 tracks of one artist (9 albums) and 10 others: the artist cannot be kept
    // apart, but its albums can.
    let mut cands = library(1, 9, 10);
    cands.extend((2..=11).map(|a| cand(0, a, a * 1_000)));
    let mut follows = 0;
    for seed in 0..100 {
        let order = shuffle(&cands, &opts(3), seed);
        assert!(is_permutation(&order, cands.len()));
        follows += too_close(&order, |i| cands[i].album, 1);
    }
    assert!(
        follows <= 20,
        "{follows} album pairs in a row in 100 orders"
    );
}

#[test]
fn degenerate_lists() {
    // All alike: one artist, one album, equal weights.
    let same: Vec<Candidate> = (0..50).map(|i| cand(i, 5, 7)).collect();
    let a = shuffle(&same, &opts(3), 1);
    assert!(is_permutation(&a, 50));
    assert_eq!(a, shuffle(&same, &opts(3), 1));
    assert_ne!(a, shuffle(&same, &opts(3), 2));
    // No tags at all.
    let unknown: Vec<Candidate> = (0..50).map(|i| cand(i, 0, 0)).collect();
    assert!(is_permutation(&shuffle(&unknown, &opts(3), 3), 50));
    // Two artists, one with a single track.
    let mut two: Vec<Candidate> = (0..20).map(|i| cand(i, 1, 1)).collect();
    two.push(cand(20, 2, 2));
    assert!(is_permutation(&shuffle(&two, &opts(5), 4), 21));
    // No spacing at all.
    let plain = Options {
        artist_gap: 0,
        album_apart: false,
        ..opts(0)
    };
    assert!(is_permutation(&shuffle(&library(3, 1, 5), &plain, 5), 15));
    // Weights the caller gives, broken ones included.
    let w = [1.0, f64::NAN, 0.0, -3.0, f64::INFINITY, 2.0];
    let six = library(6, 1, 1);
    assert!(is_permutation(&shuffle_weighted(&six, &w, &opts(1), 6), 6));
    assert!(is_permutation(&shuffle_weighted(&six, &[], &opts(1), 6), 6));
}

// -- Shuffle: weighting -----------------------------------------------------------------

#[test]
fn weights_follow_rating_skips_recency_and_novelty() {
    let o = opts(3);
    let base = cand(0, 1, 1);
    let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
    assert!(close(weight(&base, &o), 1.0));
    assert!(close(weight(&Candidate { rating: 5, ..base }, &o), 2.25));
    assert!(close(weight(&Candidate { rating: 4, ..base }, &o), 1.5));
    assert!(close(weight(&Candidate { rating: 3, ..base }, &o), 1.0));
    assert!(close(
        weight(&Candidate { rating: 1, ..base }, &o),
        1.0 / 2.25
    ));
    // Skipped 9 times, played 3: 1 − 0.8 · 9 / 13.
    let skipped = Candidate {
        skip_count: 9,
        ..base
    };
    assert!(close(weight(&skipped, &o), 1.0 - 0.8 * 9.0 / 13.0));
    // Played just now: 10 %; five days ago: 1 − 0.9 / e.
    let now = Candidate {
        last_played: NOW,
        ..base
    };
    assert!(close(weight(&now, &o), 0.1));
    let five = Candidate {
        last_played: NOW - 5 * DAY,
        ..base
    };
    assert!(close(weight(&five, &o), 1.0 - 0.9 / std::f64::consts::E));
    // Never played: × 1.25; a 20 s skit: × 0.5.
    let new = Candidate {
        play_count: 0,
        last_played: 0,
        ..base
    };
    assert!(close(weight(&new, &o), 1.25));
    let skit = Candidate {
        duration_ms: 20_000,
        ..base
    };
    assert!(close(weight(&skit, &o), 0.5));
    // Without "now", recency is ignored; uniform weights ignore everything.
    assert!(close(weight(&now, &Options { now: 0, ..o }), 1.0));
    let uniform = Options {
        weights: Weights::uniform(),
        ..o
    };
    let all = Candidate {
        rating: 5,
        skip_count: 4,
        last_played: NOW,
        duration_ms: 1_000,
        ..base
    };
    assert!(close(weight(&all, &uniform), 1.0));
    // Always within 0.001–1000.
    let worst = Candidate {
        rating: 1,
        skip_count: 1_000,
        play_count: 0,
        last_played: NOW,
        duration_ms: 1,
        ..base
    };
    assert!(weight(&worst, &o) >= 0.001);
}

/// How often candidate 0 comes first among `cands` over `runs` seeds.
fn first_share(cands: &[Candidate], o: &Options, runs: u64) -> f64 {
    let hits = (0..runs)
        .filter(|&seed| shuffle(cands, o, seed).first() == Some(&0))
        .count();
    hits as f64 / runs as f64
}

#[test]
fn picks_follow_the_weights() {
    let o = opts(3);
    let runs = 20_000;
    // Each pick is in proportion to weight: 2.25 / (2.25 + 1 / 2.25) = 0.835.
    let rated = [
        Candidate {
            rating: 5,
            ..cand(0, 1, 1)
        },
        Candidate {
            rating: 1,
            ..cand(1, 2, 2)
        },
    ];
    let share = first_share(&rated, &o, runs);
    assert!((share - 0.835).abs() < 0.012, "rated {share}");
    // Heard 30 days ago against an hour ago: 0.998 / (0.998 + 0.107) = 0.903.
    let recent = [
        Candidate {
            last_played: NOW - 30 * DAY,
            ..cand(0, 1, 1)
        },
        Candidate {
            last_played: NOW - 3_600,
            ..cand(1, 2, 2)
        },
    ];
    let share = first_share(&recent, &o, runs);
    assert!((share - 0.903).abs() < 0.01, "recent {share}");
    // Never played against played long ago: 1.25 / 2.25 = 0.556.
    let novel = [
        Candidate {
            play_count: 0,
            last_played: 0,
            ..cand(0, 1, 1)
        },
        cand(1, 2, 2),
    ];
    let share = first_share(&novel, &o, runs);
    assert!((share - 0.556).abs() < 0.012, "novel {share}");
    // Equal weights: every candidate first equally often.
    let ten = library(10, 1, 1);
    let mut firsts = [0u32; 10];
    for seed in 0..10_000 {
        firsts[shuffle(&ten, &o, seed)[0]] += 1;
    }
    assert!(
        firsts.iter().all(|&c| (880..=1_120).contains(&c)),
        "{firsts:?}"
    );
    // Over a whole order: often skipped tracks come late, well rated ones early.
    let mut mixed = library(60, 1, 1);
    for (i, c) in mixed.iter_mut().enumerate() {
        match i % 3 {
            0 => c.rating = 5,
            1 => c.skip_count = 20,
            _ => {}
        }
    }
    let mut mean = [0.0f64; 3];
    for seed in 0..500 {
        for (pos, &i) in shuffle(&mixed, &o, seed).iter().enumerate() {
            mean[i % 3] += pos as f64 / (20.0 * 500.0);
        }
    }
    assert!(mean[0] < 22.0 && mean[1] > 37.0, "{mean:?}");
    assert!(mean[0] < mean[2] && mean[2] < mean[1]);
}

// -- Speed ---------------------------------------------------------------------------

#[test]
fn shuffles_150k_tracks() {
    // 5,000 artists of three albums of ten, ratings and plays varied.
    let mut cands = library(5_000, 3, 10);
    for (i, c) in cands.iter_mut().enumerate() {
        c.rating = (i % 6) as u8;
        c.play_count = (i % 13) as u32;
        c.skip_count = (i % 7) as u32;
        c.last_played = NOW - (i as i64 % 400) * DAY;
    }
    let o = opts(3);
    let started = Instant::now();
    let order = shuffle(&cands, &o, 42);
    let took = started.elapsed();
    let started = Instant::now();
    let recent: Vec<usize> = order[..500].to_vec();
    let next = pick_next(&cands, &recent, &o, 43, |_| true);
    let pick_took = started.elapsed();
    println!(
        "shuffle of {}: {:.1} ms; pick_next: {:.2} ms",
        cands.len(),
        took.as_secs_f64() * 1000.0,
        pick_took.as_secs_f64() * 1000.0
    );
    assert!(is_permutation(&order, cands.len()));
    assert_eq!(too_close(&order, |i| cands[i].artist, 3), 0);
    assert_eq!(too_close(&order, |i| cands[i].album, 1), 0);
    let next = next.expect("a pick");
    assert!(!recent.contains(&next));
    if cfg!(not(debug_assertions)) {
        assert!(took.as_millis() < 100, "{took:?}");
        assert!(pick_took.as_millis() < 20, "{pick_took:?}");
    }
}

// -- One at a time -------------------------------------------------------------------

#[test]
fn picks_one_at_a_time_with_spacing() {
    let o = opts(2);
    // Artists 1, 1, 2, 3, 4, 5, 6 (albums 11, 12, 21, …).
    let mut cands = vec![cand(0, 1, 11), cand(1, 1, 12)];
    cands.extend((2..7).map(|i| cand(i, i as u64, i as u64 * 10 + 1)));
    for seed in 0..200 {
        // After artist 1 and 2: neither again, nor a repeat.
        let p = pick_next(&cands, &[0, 2], &o, seed, |_| true).expect("pick");
        assert!(p >= 3, "seed {seed}: {p}");
    }
    // Only same-artist tracks allowed: the gap gives way.
    let p = pick_next(&cands, &[0], &o, 1, |i| i < 2);
    assert_eq!(p, Some(1));
    // Only the current track allowed: it repeats.
    assert_eq!(pick_next(&cands, &[0], &o, 1, |i| i == 0), Some(0));
    assert_eq!(pick_next(&cands, &[0], &o, 1, |_| false), None);
    assert_eq!(pick_next(&[], &[], &o, 1, |_| true), None);
    // The album of the last track is avoided while another is possible.
    let albums = [cand(0, 1, 5), cand(1, 2, 5), cand(2, 3, 6)];
    let one = Options { artist_gap: 0, ..o };
    for seed in 0..100 {
        assert_eq!(
            pick_next(&albums, &[0], &one, seed, |_| true),
            Some(2),
            "seed {seed}"
        );
    }
    // Deterministic, and weighted: 5 stars against 1 star.
    let rated = [
        cand(0, 1, 1),
        Candidate {
            rating: 5,
            ..cand(1, 2, 2)
        },
        Candidate {
            rating: 1,
            ..cand(2, 3, 3)
        },
    ];
    assert_eq!(
        pick_next(&rated, &[0], &o, 9, |_| true),
        pick_next(&rated, &[0], &o, 9, |_| true)
    );
    let fives = (0..20_000u64)
        .filter(|&seed| pick_next(&rated, &[0], &o, seed, |_| true) == Some(1))
        .count();
    let share = fives as f64 / 20_000.0;
    assert!((share - 0.835).abs() < 0.012, "{share}");
}

#[test]
fn picking_through_a_list_plays_everything_once_before_repeating() {
    let cands = library(12, 2, 2);
    let o = opts(3);
    let mut recent: Vec<usize> = Vec::new();
    let mut played = HashSet::new();
    for step in 0..cands.len() as u64 {
        let p = pick_next(&cands, &recent, &o, step, |i| !played.contains(&i)).expect("pick");
        assert!(played.insert(p));
        recent.push(p);
    }
    assert_eq!(played.len(), cands.len());
    // The order kept artists apart nearly everywhere (the end may run short).
    assert!(too_close(&recent, |i| cands[i].artist, 3) <= 3);
}

// -- Similar-artist radio ------------------------------------------------------------

/// Track ids are `artist * 100 + n`.
fn radio_library() -> Vec<Candidate> {
    let mut out = Vec::new();
    for artist in 1..=5u64 {
        for n in 0..20 {
            out.push(cand(
                (artist * 100 + n) as i64,
                artist,
                artist * 1_000 + n / 10,
            ));
        }
    }
    out
}

fn artist_of(id: i64) -> u64 {
    (id / 100) as u64
}

#[test]
fn the_radio_mixes_the_seed_and_similar_artists_by_weight() {
    let tracks = radio_library();
    // Artist 1 seeds; 2 matches fully, 3 half, 4 too little; 5 is not similar.
    let similar = [(2, 1.0), (3, 0.5), (4, 0.02), (2, 0.3)];
    let o = RadioOptions {
        len: 30,
        shuffle: opts(3),
        ..RadioOptions::default()
    };
    let mut counts: HashMap<u64, usize> = HashMap::new();
    for seed in 0..100 {
        let queue = radio_queue(RadioSeed::Artist(1), &similar, &tracks, &[], &o, seed);
        assert_eq!(queue.len(), 30);
        let unique: HashSet<i64> = queue.iter().copied().collect();
        assert_eq!(unique.len(), 30, "no repeats");
        for id in &queue {
            *counts.entry(artist_of(*id)).or_default() += 1;
        }
        // Never two tracks of one artist in a row.
        let order: Vec<usize> = (0..queue.len()).collect();
        assert_eq!(too_close(&order, |i| artist_of(queue[i]), 1), 0);
    }
    assert_eq!(counts.get(&4), None);
    assert_eq!(counts.get(&5), None);
    // Shares 0.4, 0.4, 0.2 of 3,000 tracks.
    for (artist, want) in [(1, 1_200.0), (2, 1_200.0), (3, 600.0)] {
        let got = counts.get(&artist).copied().unwrap_or(0) as f64;
        assert!((got - want).abs() < want * 0.12, "artist {artist}: {got}");
    }
    assert_eq!(
        radio_queue(RadioSeed::Artist(1), &similar, &tracks, &[], &o, 5),
        radio_queue(RadioSeed::Artist(1), &similar, &tracks, &[], &o, 5)
    );
}

#[test]
fn the_radio_leaves_out_the_seed_track_exclusions_and_recent_plays() {
    let mut tracks = radio_library();
    // Half of artist 2's tracks were played yesterday.
    for c in tracks.iter_mut().filter(|c| c.artist == 2 && c.id % 2 == 0) {
        c.last_played = NOW - DAY;
    }
    // 16 fresh tracks of artist 1 (the seed and three excluded left out) and 10 of
    // artist 2: enough for 20.
    let o = RadioOptions {
        len: 20,
        shuffle: opts(2),
        ..RadioOptions::default()
    };
    let exclude = [101, 102, 103];
    let similar = [(2, 0.9)];
    for seed in 0..50 {
        let queue = radio_queue(RadioSeed::Track(100), &similar, &tracks, &exclude, &o, seed);
        assert_eq!(queue.len(), 20);
        assert!(!queue.contains(&100), "the seed track plays already");
        assert!(queue.iter().all(|id| !exclude.contains(id)));
        assert!(queue
            .iter()
            .all(|&id| artist_of(id) == 1 || artist_of(id) == 2));
        assert!(
            queue.iter().all(|&id| artist_of(id) != 2 || id % 2 == 1),
            "recent plays left out"
        );
    }
    // Not enough fresh tracks for 30: the recent ones come back.
    let long = RadioOptions { len: 30, ..o };
    let queue = radio_queue(RadioSeed::Track(100), &similar, &tracks, &exclude, &long, 1);
    assert_eq!(queue.len(), 30);
    assert!(queue.iter().any(|&id| artist_of(id) == 2 && id % 2 == 0));
}

#[test]
fn the_radio_without_matches_or_without_the_seed() {
    let tracks = radio_library();
    let o = RadioOptions {
        len: 15,
        shuffle: opts(3),
        ..RadioOptions::default()
    };
    // No similar artist in the library: the seed artist alone, albums apart.
    let alone = radio_queue(RadioSeed::Artist(3), &[], &tracks, &[], &o, 2);
    assert_eq!(alone.len(), 15);
    assert!(alone.iter().all(|&id| artist_of(id) == 3));
    let album = |id: i64| (id % 100) / 10;
    let order: Vec<usize> = (0..alone.len()).collect();
    assert!(too_close(&order, |i| album(alone[i]) as u64 + 1, 1) <= 1);
    // A seed artist without tracks: the similar artists alone.
    let others = radio_queue(RadioSeed::Artist(77), &[(4, 0.8)], &tracks, &[], &o, 3);
    assert_eq!(others.len(), 15);
    assert!(others.iter().all(|&id| artist_of(id) == 4));
    // Nothing to play.
    assert!(radio_queue(RadioSeed::Artist(77), &[], &tracks, &[], &o, 4).is_empty());
    assert!(radio_queue(RadioSeed::Artist(1), &[], &[], &[], &o, 4).is_empty());
    let none = RadioOptions { len: 0, ..o };
    assert!(radio_queue(RadioSeed::Artist(1), &[], &tracks, &[], &none, 4).is_empty());
}

#[test]
fn library_artists_meet_last_fm_names_by_key() {
    let track = |artist: &str, album_artist: &str, album: &str| TrackInfo {
        artist: artist.into(),
        album_artist: album_artist.into(),
        album: album.into(),
        ..TrackInfo::default()
    };
    let tracks = [
        track("The Beatles", "", "Abbey Road"),
        track("Simon & Garfunkel; Paul Simon", "", "Bookends"),
        track("", "Ilse Corva", "Kıyı"),
        track("the beatles", "", "Help!"),
        track("Nobody Similar", "", "X"),
    ];
    let names = radio_artists(&tracks);
    assert_eq!(
        names,
        [
            "The Beatles",
            "Simon & Garfunkel",
            "Ilse Corva",
            "Nobody Similar"
        ]
    );
    let similar = [
        SimilarArtist {
            name: "Beatles, The".into(),
            match_score: 0.9,
            mbid: None,
        },
        SimilarArtist {
            name: "Simon and Garfunkel".into(),
            match_score: 0.6,
            mbid: None,
        },
        SimilarArtist {
            name: "ILSE CORVA".into(),
            match_score: 0.3,
            mbid: None,
        },
        SimilarArtist {
            name: "Not In The Library".into(),
            match_score: 1.0,
            mbid: None,
        },
    ];
    let keys = similar_keys(&match_library(&similar, &names), &names);
    let from_tracks: Vec<u64> = tracks
        .iter()
        .map(|t| Candidate::from_track(0, t, 0).artist)
        .collect();
    assert_eq!(
        keys,
        [
            (from_tracks[0], 0.9),
            (from_tracks[1], 0.6),
            (from_tracks[2], 0.3)
        ]
    );
    // Candidates: the first value of the artist tag, the tree's album.
    assert_eq!(from_tracks[0], from_tracks[3]);
    assert_eq!(from_tracks[1], artist_key("Simon & Garfunkel"));
    let c = Candidate::from_track(9, &tracks[2], 4);
    assert_eq!(
        (c.id, c.artist, c.album, c.skip_count),
        (
            9,
            artist_key("Ilse Corva"),
            album_key("Ilse Corva", "Kıyı"),
            4
        )
    );
    assert_ne!(album_key("A", "X"), album_key("B", "X"));
    assert_eq!(album_key("A", ""), 0);
    assert_eq!(smart_shuffle::artist_key("  "), 0);
}

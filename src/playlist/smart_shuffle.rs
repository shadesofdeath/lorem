//! Smart shuffle (Faz 29): a random order that keeps the same artist / album apart
//! and weighs tracks by rating, plays, skips and how recently they were heard.
//!
//! * [`shuffle`] orders a whole list at once (a "smart shuffle" playback order, the
//!   similar-artist radio); [`pick_next`] picks one track at a time, for an engine
//!   that decides as it goes (as the Shuffle order does today).
//! * Spacing: two tracks of one artist have at least [`Options::artist_gap`] other
//!   tracks between them, and two tracks of one album do not follow each other
//!   ([`Options::album_apart`]), as far as the list allows. An artist with too many
//!   tracks for the gap gets the largest gap its share allows. When every track is
//!   by one artist (or none is tagged), albums take the artists' place. The order
//!   is planned to the end: an artist or album whose tracks left would no longer
//!   fit apart goes first (the bound of task scheduling with cooldowns).
//! * Weighting ([`weight`], [`Weights`]): every pick is random with probability in
//!   proportion to the track's weight among the tracks allowed at that point (a
//!   weighted shuffle); with equal weights and no spacing it is a uniform shuffle.
//! * Deterministic: the same candidates, options and seed give the same order. The
//!   random numbers come from the playlist module's xorshift generator; nothing
//!   global is read (not even the clock: [`Options::now`]).
//! * Candidates are plain data: build them from playlist items or library rows with
//!   [`Candidate::from_track`] and skip counts from `Db::skip_stats`.

use super::ops::XorShift;
use crate::library::db::split_values;
use crate::library::stats;
use crate::library::track::TrackInfo;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

const DAY: f64 = 86_400.0;
/// Positions [`shuffle`] looks ahead in an artist's order for a track of another
/// album than the one just placed.
const ALBUM_LOOKAHEAD: usize = 64;
/// Other artists [`shuffle`] draws when the drawn artist has only tracks of the
/// album just placed.
const ALBUM_REDRAWS: usize = 8;
/// Positions on each side of a misplaced track where [`shuffle`]'s repair pass looks
/// for a track to swap it with.
const REPAIR_WINDOW: usize = 512;
/// [`pick_next`] does not repeat a track among the last this many distinct entries
/// of its history (or the last half of the list, when that is fewer).
const REPEAT_WINDOW: usize = 1_000;
/// Weights are scaled to integers below this (exact sums, no drift).
const WEIGHT_SCALE: f64 = (1u64 << 40) as f64;

/// One track to order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Candidate {
    /// The caller's id (a library track id, a playlist item id); [`shuffle`] and
    /// [`pick_next`] return positions in the candidate list, not ids.
    pub id: i64,
    /// [`artist_key`]; 0 = unknown (never kept apart from others).
    pub artist: u64,
    /// [`album_key`]; 0 = unknown.
    pub album: u64,
    /// 0 = unrated, 1–5 stars.
    pub rating: u8,
    pub play_count: u32,
    pub skip_count: u32,
    /// Unix seconds; 0 = never.
    pub last_played: i64,
    /// 0 = unknown.
    pub duration_ms: u64,
}

impl Candidate {
    /// The candidate of a track: the artist is the artist tag's first value (the
    /// album artist's when the tag is blank), so the artists of a compilation are
    /// kept apart one by one; the album is the library tree's (album artist, else
    /// artist; album).
    pub fn from_track(id: i64, track: &TrackInfo, skip_count: u32) -> Candidate {
        let artist = if track.artist.trim().is_empty() {
            &track.album_artist
        } else {
            &track.artist
        };
        Candidate {
            id,
            artist: artist_key(artist),
            album: album_key(track.album_artist_or_artist(), &track.album),
            rating: track.rating.min(5),
            play_count: track.play_count,
            skip_count,
            last_played: track.last_played,
            duration_ms: track.duration_ms,
        }
    }
}

/// The artist key of an artist tag: its first value (`A; B` → `A`), folded as the
/// library folds names ([`stats::name_key`]); 0 when blank.
pub fn artist_key(artist_tag: &str) -> u64 {
    split_values(artist_tag)
        .first()
        .map_or(0, |first| stats::name_key(first))
}

/// The album key of an album under its artist (album artist, else artist); 0 when
/// the album is blank.
pub fn album_key(album_artist_or_artist: &str, album: &str) -> u64 {
    stats::album_key(
        stats::name_key(album_artist_or_artist),
        stats::name_key(album),
    )
}

/// How [`weight`] weighs a candidate; each factor multiplies the weight (1 = no
/// change), and the result is kept within 0.001–1000.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Weights {
    /// Each star above 3 multiplies the weight by this, each star below divides it
    /// (1.5: 1 star 0.44, 5 stars 2.25). Unrated tracks weigh as 3 stars.
    pub per_star: f64,
    /// × (1 − `skip_penalty` · skips / (skips + plays + 1)): a track skipped 9 times
    /// and never played keeps 28 %.
    pub skip_penalty: f64,
    /// × (1 − `recent_penalty` · e^(−days since last played / `recent_days`)): a
    /// track just played keeps 10 %, after `recent_days` 67 %.
    pub recent_penalty: f64,
    pub recent_days: f64,
    /// Never-played tracks: × this.
    pub unplayed_bonus: f64,
    /// Tracks shorter than `short_ms` (intros, skits; unknown lengths are not
    /// short): × `short_factor`.
    pub short_ms: u64,
    pub short_factor: f64,
}

impl Default for Weights {
    fn default() -> Weights {
        Weights {
            per_star: 1.5,
            skip_penalty: 0.8,
            recent_penalty: 0.9,
            recent_days: 5.0,
            unplayed_bonus: 1.25,
            short_ms: 30_000,
            short_factor: 0.5,
        }
    }
}

impl Weights {
    /// Every track weighs the same: a plain shuffle with spacing.
    pub fn uniform() -> Weights {
        Weights {
            per_star: 1.0,
            skip_penalty: 0.0,
            recent_penalty: 0.0,
            recent_days: 1.0,
            unplayed_bonus: 1.0,
            short_ms: 0,
            short_factor: 1.0,
        }
    }
}

/// Options of [`shuffle`] and [`pick_next`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    /// Other tracks at least between two tracks of one artist (0 = no spacing).
    pub artist_gap: usize,
    /// No two tracks of one album in a row, when avoidable.
    pub album_apart: bool,
    /// Unix seconds, for how recently tracks were played; 0 = recency ignored.
    pub now: i64,
    pub weights: Weights,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            artist_gap: 3,
            album_apart: true,
            now: 0,
            weights: Weights::default(),
        }
    }
}

/// The weight of a candidate (see [`Weights`]); between 0.001 and 1000.
pub fn weight(c: &Candidate, opts: &Options) -> f64 {
    let w = &opts.weights;
    let mut x = 1.0;
    if (1..=5).contains(&c.rating) {
        x *= w.per_star.powi(i32::from(c.rating) - 3);
    }
    let (plays, skips) = (f64::from(c.play_count), f64::from(c.skip_count));
    if c.skip_count > 0 {
        x *= 1.0 - w.skip_penalty * skips / (skips + plays + 1.0);
    }
    if opts.now > 0 && c.last_played > 0 {
        let days = (opts.now - c.last_played).max(0) as f64 / DAY;
        let fade = if w.recent_days > 0.0 {
            (-days / w.recent_days).exp()
        } else {
            0.0
        };
        x *= 1.0 - w.recent_penalty * fade;
    }
    if c.play_count == 0 && c.last_played == 0 {
        x *= w.unplayed_bonus;
    }
    if c.duration_ms > 0 && c.duration_ms < w.short_ms {
        x *= w.short_factor;
    }
    if x.is_nan() {
        return 0.001;
    }
    x.clamp(0.001, 1000.0)
}

/// A smart-shuffled order of `cands`: positions in the list, each once. Weights are
/// [`weight`]s; see the module notes for the spacing. 150,000 candidates take
/// ~30 ms (release build).
pub fn shuffle(cands: &[Candidate], opts: &Options, seed: u64) -> Vec<usize> {
    let weights: Vec<f64> = cands.iter().map(|c| weight(c, opts)).collect();
    shuffle_weighted(cands, &weights, opts, seed)
}

/// [`shuffle`] with the caller's weights (one per candidate, any positive scale;
/// missing, zero, negative or non-finite weights count as the smallest given).
/// `opts.weights` and `opts.now` are not used.
pub fn shuffle_weighted(
    cands: &[Candidate],
    weights: &[f64],
    opts: &Options,
    seed: u64,
) -> Vec<usize> {
    let n = cands.len();
    if n <= 1 {
        return (0..n).collect();
    }
    let mut draw = Draw::new(cands, weights, opts, seed);
    let mut out = Vec::with_capacity(n);
    for s in 0..n {
        match draw.next(s) {
            Some(t) => out.push(t),
            None => break,
        }
    }
    if out.len() < n {
        // Not expected; every candidate still comes once.
        let mut seen = vec![false; n];
        for &t in &out {
            seen[t] = true;
        }
        out.extend((0..n).filter(|&t| !seen[t]));
    }
    draw.spacing().repair(&mut out);
    out
}

/// Positions a group with `left` tracks and spacing `gap` still needs.
fn group_need(left: usize, gap: usize) -> usize {
    if left == 0 {
        0
    } else {
        (left - 1) * (gap + 1) + 1
    }
}

/// Positions an album with `left` tracks needs when no two may follow each other.
fn album_need(left: usize) -> usize {
    (2 * left).saturating_sub(1)
}

/// Ids grouped by key: group `g`'s are `items[start[g]..start[g + 1]]`, each group
/// in ascending `race` order (a weighted random order: sorting by −ln U / w orders as
/// drawing one by one in proportion to weight).
fn grouped(keys: &[u32], groups: usize, race: &[u64]) -> (Vec<usize>, Vec<u32>) {
    let mut start = vec![0usize; groups + 1];
    for &k in keys.iter().filter(|&&k| k != u32::MAX) {
        start[k as usize + 1] += 1;
    }
    for g in 0..groups {
        start[g + 1] += start[g];
    }
    let mut fill = start.clone();
    let mut items = vec![0u32; start[groups]];
    for (i, &k) in keys.iter().enumerate() {
        if let Some(slot) = fill.get_mut(k as usize) {
            items[*slot] = i as u32;
            *slot += 1;
        }
    }
    for g in 0..groups {
        items[start[g]..start[g + 1]].sort_unstable_by_key(|&i| race[i as usize]);
    }
    (start, items)
}

/// Dense ids of non-zero keys (0 = a new id each); returns the ids and their count.
fn dense_ids(keys: impl Iterator<Item = u64>, zero_alone: bool) -> (Vec<u32>, usize) {
    let mut ids: HashMap<u64, u32, Prehashed> = HashMap::default();
    let mut count = 0u32;
    let out = keys
        .map(|key| {
            let mut fresh = || {
                count += 1;
                count - 1
            };
            if key != 0 {
                *ids.entry(key).or_insert_with(fresh)
            } else if zero_alone {
                fresh()
            } else {
                u32::MAX
            }
        })
        .collect();
    (out, count as usize)
}

/// The state of one [`shuffle_weighted`] draw.
///
/// * Groups are artists (albums when there is one artist at most); each group's
///   tracks wait in `order` in a weighted random order.
/// * Each position draws a group in proportion to its remaining weight (Fenwick
///   tree); a placed group waits its gap in `ring`. Together that draws every
///   track in proportion to its weight among the tracks allowed there.
/// * A group whose spacing would no longer fit goes first ([`Urgency`]); with the
///   album rule between artists, so does an album whose tracks would otherwise have
///   to follow each other.
struct Draw<'a> {
    cands: &'a [Candidate],
    scaled: Vec<u64>,
    rng: XorShift,
    group_of: Vec<u32>,
    /// Tracks by group: group `g`'s are `order[start[g]..start[g + 1]]`, the next
    /// one at `head[g]`.
    order: Vec<u32>,
    /// Where each track is in `order`.
    pos: Vec<u32>,
    start: Vec<usize>,
    head: Vec<usize>,
    left: Vec<usize>,
    weight_left: Vec<u64>,
    /// The fewest other tracks between two of a group: the gap asked for, or less
    /// when the group has too many tracks for it.
    gap: Vec<usize>,
    /// Groups that may be drawn, with their remaining weight (`in_tree`, 0 = not).
    tree: Fenwick,
    in_tree: Vec<u64>,
    /// Groups waiting for their gap, by the position they may go again (modulo).
    ring: Vec<Vec<u32>>,
    urgent: Urgency,
    album_apart: bool,
    last_album: u64,
    /// The album rule between artist groups (`album_rule`), by album index: each
    /// album's tracks in a weighted random order (`album_tracks`, CSR by
    /// `album_start`), the first not placed at or after `album_head`.
    album_rule: bool,
    album_ix: Vec<u32>,
    last_album_ix: u32,
    album_start: Vec<usize>,
    album_tracks: Vec<u32>,
    album_head: Vec<usize>,
    album_left: Vec<usize>,
    placed: Vec<bool>,
    album_urgent: Urgency,
}

impl<'a> Draw<'a> {
    fn new(cands: &'a [Candidate], weights: &[f64], opts: &Options, seed: u64) -> Draw<'a> {
        let n = cands.len();
        let mut rng = XorShift::new(seed);
        let scaled = scale_weights(weights, n);
        let race: Vec<u64> = scaled
            .iter()
            .map(|&w| (-unit(&mut rng).ln() / w as f64).to_bits())
            .collect();

        // Groups: artists, or albums when there is one artist at most. An unknown
        // artist (album) makes a group of its own.
        let first_artist = cands.iter().map(|c| c.artist).find(|&a| a != 0);
        let artists = cands
            .iter()
            .any(|c| c.artist != 0 && Some(c.artist) != first_artist);
        let gap_for = if artists || opts.album_apart {
            opts.artist_gap.max(usize::from(!artists))
        } else {
            0
        };
        let (group_of, groups) = dense_ids(
            cands.iter().map(|c| {
                if artists {
                    c.artist
                } else if opts.album_apart {
                    c.album
                } else {
                    0
                }
            }),
            true,
        );
        let (start, order) = grouped(&group_of, groups, &race);
        let mut pos = vec![0u32; n];
        for (p, &t) in order.iter().enumerate() {
            pos[t as usize] = p as u32;
        }
        let left: Vec<usize> = (0..groups).map(|g| start[g + 1] - start[g]).collect();
        let mut weight_left = vec![0u64; groups];
        for (i, &g) in group_of.iter().enumerate() {
            weight_left[g as usize] += scaled[i];
        }
        let gap: Vec<usize> = left
            .iter()
            .map(|&m| {
                if m <= 1 {
                    0
                } else {
                    gap_for.min((n - m) / (m - 1))
                }
            })
            .collect();
        let needs: Vec<usize> = (0..groups).map(|g| group_need(left[g], gap[g])).collect();
        let ring_len = gap.iter().copied().max().unwrap_or(0) + 2;

        let album_rule = artists && opts.album_apart;
        let (album_ix, albums) = if album_rule {
            dense_ids(cands.iter().map(|c| c.album), false)
        } else {
            (Vec::new(), 0)
        };
        let (album_start, album_tracks) = grouped(&album_ix, albums, &race);
        let album_left: Vec<usize> = (0..albums)
            .map(|a| album_start[a + 1] - album_start[a])
            .collect();
        let album_needs: Vec<usize> = album_left.iter().map(|&l| album_need(l)).collect();

        Draw {
            cands,
            scaled,
            rng,
            group_of,
            order,
            pos,
            head: start[..groups].to_vec(),
            start,
            left,
            tree: Fenwick::new(&weight_left),
            in_tree: weight_left.clone(),
            weight_left,
            gap,
            ring: vec![Vec::new(); ring_len],
            urgent: Urgency::new(&needs),
            album_apart: opts.album_apart,
            last_album: 0,
            album_rule,
            album_ix,
            last_album_ix: u32::MAX,
            album_head: album_start[..albums].to_vec(),
            album_start,
            album_tracks,
            album_left,
            placed: vec![false; if album_rule { n } else { 0 }],
            album_urgent: Urgency::new(&album_needs),
        }
    }

    /// The track for position `s` (asked for in order, each once).
    fn next(&mut self, s: usize) -> Option<usize> {
        self.release(s);
        let positions = self.order.len() - s;
        let in_tree = &self.in_tree;
        let mut forced = self.urgent.due(positions, &mut self.rng, |g| in_tree[g]);
        if forced.is_none() && self.album_rule {
            forced = self.album_due(positions);
        }
        let g = match forced {
            Some(g) => {
                if self.album_apart && self.last_album != 0 {
                    self.other_album_first(g);
                }
                g
            }
            None => {
                let g = self.draw_group(s)?;
                self.avoid_last_album(g, positions)
            }
        };
        Some(self.place(g, s))
    }

    /// Groups whose gap ends at position `s` may be drawn again.
    fn release(&mut self, s: usize) {
        let len = self.ring.len();
        let mut due = std::mem::take(&mut self.ring[s % len]);
        for &g in &due {
            let g = g as usize;
            if self.left[g] > 0 && self.in_tree[g] == 0 {
                self.in_tree[g] = self.weight_left[g];
                self.tree.add(g, self.weight_left[g]);
            }
        }
        due.clear();
        self.ring[s % len] = due;
    }

    /// A group drawn by weight; when every group left is waiting, the one due
    /// first comes early (breaking its gap: nothing else is left).
    fn draw_group(&mut self, s: usize) -> Option<usize> {
        if self.tree.total > 0 {
            return Some(self.tree.find(self.rng.below(self.tree.total)));
        }
        let len = self.ring.len();
        (1..=len)
            .find_map(|k| self.ring[(s + k) % len].pop())
            .map(|g| g as usize)
    }

    /// The group of an album that must go now ([`Urgency`] with gap 1), with that
    /// album's track brought to the group's front.
    fn album_due(&mut self, positions: usize) -> Option<usize> {
        let (tracks, start, head) = (&self.album_tracks, &self.album_start, &self.album_head);
        let (placed, group_of, in_tree) = (&self.placed, &self.group_of, &self.in_tree);
        let ready = |a: usize| -> Option<u32> {
            tracks
                .get(head[a]..start[a + 1])?
                .iter()
                .copied()
                .find(|&t| {
                    let t = t as usize;
                    !placed[t] && in_tree[group_of[t] as usize] > 0
                })
        };
        let last = self.last_album_ix as usize;
        let a = self.album_urgent.due(positions, &mut self.rng, |a| {
            u64::from(a != last && ready(a).is_some())
        })?;
        let t = ready(a)?;
        let g = self.group_of[t as usize] as usize;
        self.bring_to_front(g, t);
        Some(g)
    }

    /// With the album rule, a track of another album than the one just placed:
    /// later in the drawn group (looking a little ahead), else from another group
    /// drawn instead. Keeps `g` when that fails or nothing else is left.
    fn avoid_last_album(&mut self, g: usize, positions: usize) -> usize {
        if !self.album_apart || self.last_album == 0 || self.other_album_first(g) {
            return g;
        }
        let all_alike = self
            .album_left
            .get(self.last_album_ix as usize)
            .is_some_and(|&l| l >= positions);
        if all_alike || self.tree.total <= self.in_tree[g] {
            return g;
        }
        let mut out_of_tree = vec![g];
        self.tree.sub(g, self.in_tree[g]);
        let mut chosen = g;
        for _ in 0..ALBUM_REDRAWS {
            if self.tree.total == 0 {
                break;
            }
            let h = self.tree.find(self.rng.below(self.tree.total));
            if self.other_album_first(h) {
                chosen = h;
                break;
            }
            out_of_tree.push(h);
            self.tree.sub(h, self.in_tree[h]);
        }
        for h in out_of_tree {
            self.tree.add(h, self.in_tree[h]);
        }
        chosen
    }

    /// Brings the group's first track of another album than the one just placed
    /// (looking [`ALBUM_LOOKAHEAD`] tracks ahead) to its front; false when none.
    fn other_album_first(&mut self, g: usize) -> bool {
        let from = self.head[g];
        let end = self.start[g + 1].min(from + ALBUM_LOOKAHEAD);
        let album = |t: u32| self.cands.get(t as usize).map_or(0, |c| c.album);
        let Some(p) = (from..end).find(|&p| album(self.order[p]) != self.last_album) else {
            return false;
        };
        let t = self.order[p];
        self.bring_to_front(g, t);
        true
    }

    /// Moves track `t` to the front of its group `g`; the tracks it passes move one
    /// place back (the group's order otherwise kept).
    fn bring_to_front(&mut self, g: usize, t: u32) {
        let (from, to) = (self.head[g], self.pos[t as usize] as usize);
        if to <= from || to >= self.start[g + 1] {
            return;
        }
        self.order[from..=to].rotate_right(1);
        for p in from..=to {
            let x = self.order[p] as usize;
            self.pos[x] = p as u32;
        }
    }

    /// Places group `g`'s next track at position `s`.
    fn place(&mut self, g: usize, s: usize) -> usize {
        let t = self.order[self.head[g]];
        self.head[g] += 1;
        self.left[g] -= 1;
        self.urgent.set(g, group_need(self.left[g], self.gap[g]));
        self.weight_left[g] -= self.scaled[t as usize];
        if self.in_tree[g] > 0 {
            self.tree.sub(g, self.in_tree[g]);
            self.in_tree[g] = 0;
        }
        if self.left[g] > 0 {
            if self.gap[g] == 0 {
                self.in_tree[g] = self.weight_left[g];
                self.tree.add(g, self.weight_left[g]);
            } else {
                let len = self.ring.len();
                self.ring[(s + self.gap[g] + 1) % len].push(g as u32);
            }
        }
        self.last_album = self.cands.get(t as usize).map_or(0, |c| c.album);
        if self.album_rule {
            self.place_album(t);
        }
        t as usize
    }

    /// Takes a placed track out of its album's tracks left.
    fn place_album(&mut self, t: u32) {
        self.placed[t as usize] = true;
        let a = self.album_ix[t as usize];
        self.last_album_ix = a;
        let a = a as usize;
        let Some(left) = self.album_left.get_mut(a) else {
            return;
        };
        *left -= 1;
        let need = album_need(*left);
        self.album_urgent.set(a, need);
        let end = self.album_start[a + 1];
        while self.album_head[a] < end
            && self.placed[self.album_tracks[self.album_head[a]] as usize]
        {
            self.album_head[a] += 1;
        }
    }

    fn spacing(&self) -> Spacing<'_> {
        Spacing {
            group_of: &self.group_of,
            gap: &self.gap,
            cands: self.cands,
            albums: self.album_rule,
        }
    }
}

const NONE: u32 = u32::MAX;

/// Groups (or albums) by the positions their spacing still needs; see
/// [`Urgency::due`]. Needs only shrink, so the largest one is found by walking down
/// from the last one: O(1) per step overall.
struct Urgency {
    /// The groups that need each number of positions (2 or more), as linked lists.
    first: Vec<u32>,
    count: Vec<u32>,
    next: Vec<u32>,
    prev: Vec<u32>,
    need: Vec<usize>,
    /// The largest need with a group; below 2 when no group needs 2 or more.
    top: usize,
}

impl Urgency {
    fn new(needs: &[usize]) -> Urgency {
        let top = needs.iter().copied().max().unwrap_or(0);
        let mut u = Urgency {
            first: vec![NONE; top + 1],
            count: vec![0; top + 1],
            next: vec![NONE; needs.len()],
            prev: vec![NONE; needs.len()],
            need: needs.to_vec(),
            top,
        };
        for (g, &need) in needs.iter().enumerate() {
            u.link(g, need);
        }
        u.settle();
        u
    }

    fn link(&mut self, g: usize, need: usize) {
        if need < 2 {
            return;
        }
        let head = self.first[need];
        self.next[g] = head;
        self.prev[g] = NONE;
        if let Some(p) = self.prev.get_mut(head as usize) {
            *p = g as u32;
        }
        self.first[need] = g as u32;
        self.count[need] += 1;
    }

    fn unlink(&mut self, g: usize, need: usize) {
        if need < 2 {
            return;
        }
        let (before, after) = (self.prev[g], self.next[g]);
        match self.next.get_mut(before as usize) {
            Some(n) => *n = after,
            None => self.first[need] = after,
        }
        if let Some(p) = self.prev.get_mut(after as usize) {
            *p = before;
        }
        self.count[need] -= 1;
    }

    fn settle(&mut self) {
        while self.top >= 2 && self.count[self.top] == 0 {
            self.top -= 1;
        }
    }

    /// Group `g` now needs `need` positions (needs only shrink).
    fn set(&mut self, g: usize, need: usize) {
        let before = self.need[g];
        if before != need {
            self.unlink(g, before);
            self.need[g] = need;
            self.link(g, need);
            self.settle();
        }
    }

    /// The group that must go now, if any: when `p` groups each need `top`
    /// positions (the most), the last of them to go needs `top + p − 1` positions
    /// from here (the task-scheduler bound), so once `top + p` exceeds the positions
    /// left one of them goes now. Of those that `weight` gives more than 0 (the
    /// ones that may go), one is drawn in proportion to it.
    fn due(
        &self,
        positions: usize,
        rng: &mut XorShift,
        weight: impl Fn(usize) -> u64,
    ) -> Option<usize> {
        let top = self.top;
        if top < 2 || top + self.count[top] as usize <= positions {
            return None;
        }
        let (mut total, mut chosen) = (0u64, None);
        let mut g = self.first[top];
        while let Some(&after) = self.next.get(g as usize) {
            let w = weight(g as usize);
            if w > 0 {
                total = total.saturating_add(w);
                if rng.below(total) < w {
                    chosen = Some(g as usize);
                }
            }
            g = after;
        }
        chosen
    }
}

/// The spacing rules of one [`shuffle_weighted`] call, for its repair pass.
struct Spacing<'a> {
    group_of: &'a [u32],
    gap: &'a [usize],
    cands: &'a [Candidate],
    /// Neighbours of one album break the rule (artist groups; album groups have it
    /// in their gap).
    albums: bool,
}

impl Spacing<'_> {
    /// Whether the track at `p` keeps its group's gap and its album apart.
    fn fits(&self, order: &[usize], p: usize) -> bool {
        let Some(&t) = order.get(p) else {
            return true;
        };
        let g = self.group_of.get(t).copied().unwrap_or(u32::MAX);
        let k = self.gap.get(g as usize).copied().unwrap_or(0);
        if k > 0 {
            let near = p.saturating_sub(k)..(p + k + 1).min(order.len());
            if near
                .filter(|&q| q != p)
                .any(|q| self.group_of.get(order[q]).copied() == Some(g))
            {
                return false;
            }
        }
        if self.albums {
            let album = |q: usize| self.cands.get(order[q]).map_or(0, |c| c.album);
            let a = album(p);
            if a != 0
                && ((p > 0 && album(p - 1) == a) || (p + 1 < order.len() && album(p + 1) == a))
            {
                return false;
            }
        }
        true
    }

    /// The draw can run short at the end (the tracks left all of one artist or
    /// album): swaps each misplaced track with the nearest track (within
    /// [`REPAIR_WINDOW`] positions) such that both then fit. A swap never breaks a
    /// rule elsewhere, as every rule relates two tracks of one group or album.
    /// Bounded work: lists that cannot be spaced give up quickly.
    fn repair(&self, order: &mut [usize]) {
        let n = order.len();
        let mut budget = 4 * n + 4_096;
        for p in 0..n {
            if self.fits(order, p) {
                continue;
            }
            'search: for d in 1..=REPAIR_WINDOW.min(n) {
                let after = p.checked_add(d).filter(|&j| j < n);
                let before = p.checked_sub(d);
                if after.is_none() && before.is_none() {
                    break;
                }
                for j in [after, before].into_iter().flatten() {
                    if budget == 0 {
                        return;
                    }
                    budget -= 1;
                    order.swap(p, j);
                    if self.fits(order, p) && self.fits(order, j) {
                        break 'search;
                    }
                    order.swap(p, j);
                }
            }
        }
    }
}

/// The next track for an engine that picks one at a time: a candidate position
/// `allowed` accepts, drawn in proportion to [`weight`].
///
/// `recent` is what was played, oldest first, the current track last (positions in
/// `cands`). The pick is not among the last [`REPEAT_WINDOW`] distinct entries of
/// `recent` (nor the last half of the list), not by an artist of the last
/// [`Options::artist_gap`] entries, and not from the album of the last entry. When
/// nothing qualifies, the album rule goes first, then the artist gap shrinks, then
/// recent tracks are allowed again (except the current one, while another is
/// allowed). `None`: `allowed` accepts no candidate. One call reads every candidate
/// once (~3 ms for 150,000, release build).
pub fn pick_next(
    cands: &[Candidate],
    recent: &[usize],
    opts: &Options,
    seed: u64,
    allowed: impl Fn(usize) -> bool,
) -> Option<usize> {
    let n = cands.len();
    if n == 0 {
        return None;
    }
    let mut rng = XorShift::new(seed);
    let current = recent.last().copied().filter(|&i| i < n);
    let window = REPEAT_WINDOW.min(n / 2);
    let mut repeat = vec![false; n];
    let mut marked = 0;
    for &i in recent.iter().rev() {
        if marked >= window {
            break;
        }
        if let Some(r) = repeat.get_mut(i) {
            if !*r {
                *r = true;
                marked += 1;
            }
        }
    }
    let artists_before: Vec<u64> = recent
        .iter()
        .rev()
        .filter_map(|&i| cands.get(i))
        .map(|c| c.artist)
        .take(opts.artist_gap)
        .collect();
    let last_album = current.and_then(|i| cands.get(i)).map_or(0, |c| c.album);

    let weights: Vec<f64> = cands.iter().map(|c| weight(c, opts)).collect();
    let mut draw = |ok: &dyn Fn(usize) -> bool| -> Option<usize> {
        let mut total = 0.0;
        let mut picked = None;
        for (i, &w) in weights.iter().enumerate() {
            if !ok(i) || !allowed(i) {
                continue;
            }
            total += w;
            if unit(&mut rng) * total <= w {
                picked = Some(i);
            }
        }
        picked
    };
    let spaced = |i: usize, gap: usize, album: bool| -> bool {
        let Some(c) = cands.get(i) else {
            return false;
        };
        if repeat.get(i).copied().unwrap_or(false) || Some(i) == current {
            return false;
        }
        if c.artist != 0 && artists_before.iter().take(gap).any(|&a| a == c.artist) {
            return false;
        }
        !(album && c.album != 0 && c.album == last_album)
    };
    if opts.album_apart {
        if let Some(i) = draw(&|i| spaced(i, opts.artist_gap, true)) {
            return Some(i);
        }
    }
    for gap in (0..=opts.artist_gap).rev() {
        if let Some(i) = draw(&|i| spaced(i, gap, false)) {
            return Some(i);
        }
    }
    draw(&|i| Some(i) != current).or_else(|| draw(&|_| true))
}

/// Per-candidate weights as integers: the largest weight is 2^40, none is 0.
fn scale_weights(weights: &[f64], n: usize) -> Vec<u64> {
    let valid = |w: f64| w.is_finite() && w > 0.0;
    let max = weights
        .iter()
        .copied()
        .filter(|&w| valid(w))
        .fold(0.0f64, f64::max);
    let min = weights
        .iter()
        .copied()
        .filter(|&w| valid(w))
        .fold(f64::INFINITY, f64::min);
    let (max, min) = if max > 0.0 { (max, min) } else { (1.0, 1.0) };
    (0..n)
        .map(|i| {
            let w = weights.get(i).copied().filter(|&w| valid(w)).unwrap_or(min);
            ((w / max * WEIGHT_SCALE).round() as u64).max(1)
        })
        .collect()
}

/// A uniform random number in (0, 1].
fn unit(rng: &mut XorShift) -> f64 {
    ((rng.next_u64() >> 11) + 1) as f64 * (1.0 / (1u64 << 53) as f64)
}

/// A Fenwick (binary indexed) tree of integer weights: add, remove and draw by
/// cumulative weight in O(log n).
struct Fenwick {
    tree: Vec<u64>,
    total: u64,
}

impl Fenwick {
    fn new(weights: &[u64]) -> Fenwick {
        let len = weights.len();
        let mut tree = vec![0u64; len + 1];
        for (i, &w) in weights.iter().enumerate() {
            tree[i + 1] = tree[i + 1].wrapping_add(w);
            let parent = (i + 1) + ((i + 1) & (i + 1).wrapping_neg());
            if parent <= len {
                tree[parent] = tree[parent].wrapping_add(tree[i + 1]);
            }
        }
        Fenwick {
            tree,
            total: weights.iter().sum(),
        }
    }

    fn add(&mut self, i: usize, w: u64) {
        self.total += w;
        let mut k = i + 1;
        while let Some(node) = self.tree.get_mut(k) {
            *node = node.wrapping_add(w);
            k += k & k.wrapping_neg();
        }
    }

    fn sub(&mut self, i: usize, w: u64) {
        self.total -= w;
        let mut k = i + 1;
        while let Some(node) = self.tree.get_mut(k) {
            *node = node.wrapping_sub(w);
            k += k & k.wrapping_neg();
        }
    }

    /// The index whose cumulative range holds `r` (`r < total`).
    fn find(&self, mut r: u64) -> usize {
        let len = self.tree.len() - 1;
        let mut pos = 0;
        let mut step = if len == 0 {
            0
        } else {
            1 << (usize::BITS - 1 - len.leading_zeros())
        };
        while step > 0 {
            let next = pos + step;
            if let Some(&node) = self.tree.get(next) {
                if node <= r {
                    pos = next;
                    r -= node;
                }
            }
            step >>= 1;
        }
        pos.min(len.saturating_sub(1))
    }
}

/// Cheap hashing of `u64` keys (the fmix64 finalizer). Keys are mostly hashes
/// already, but callers may give small numbers, and those must spread over the
/// table's buckets and tag bits all the same.
#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(b);
        }
    }

    fn write_u64(&mut self, n: u64) {
        let mut z = n ^ (n >> 33);
        z = z.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        z ^= z >> 33;
        z = z.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
        self.0 = z ^ (z >> 33);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

type Prehashed = BuildHasherDefault<KeyHasher>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fenwick_draws_by_cumulative_weight() {
        let mut t = Fenwick::new(&[3, 0, 5, 2]);
        assert_eq!(t.total, 10);
        let found: Vec<usize> = (0..10).map(|r| t.find(r)).collect();
        assert_eq!(found, [0, 0, 0, 2, 2, 2, 2, 2, 3, 3]);
        t.sub(2, 5);
        t.add(1, 4);
        let found: Vec<usize> = (0..t.total).map(|r| t.find(r)).collect();
        assert_eq!(found, [0, 0, 0, 1, 1, 1, 1, 3, 3]);
        let one = Fenwick::new(&[7]);
        assert_eq!(one.find(6), 0);
    }

    #[test]
    fn weights_scale_to_integers() {
        assert_eq!(
            scale_weights(&[2.0, 1.0, f64::NAN, -1.0], 5),
            [1 << 40, 1 << 39, 1 << 39, 1 << 39, 1 << 39]
        );
        assert_eq!(scale_weights(&[], 2), [1 << 40, 1 << 40]);
    }

    #[test]
    fn urgency_follows_the_task_scheduler_bound() {
        let mut rng = XorShift::new(1);
        // Group 0 needs 7 positions, groups 1 and 2 need 4 each, group 3 one.
        let mut u = Urgency::new(&[7, 4, 4, 1]);
        // A group that needs every position left goes now.
        assert_eq!(u.due(8, &mut rng, |_| 1), None);
        assert_eq!(u.due(7, &mut rng, |_| 1), Some(0));
        assert_eq!(u.due(7, &mut rng, |g| u64::from(g != 0)), None, "waiting");
        // Group 0 placed: it needs 4 too, so three groups tie at 4 and the last of
        // them needs positions 3 to 6.
        u.set(0, 4);
        assert_eq!(u.due(7, &mut rng, |_| 1), None);
        assert_eq!(u.due(6, &mut rng, |g| u64::from(g == 2)), Some(2));
        assert_eq!(u.due(6, &mut rng, |g| u64::from(g == 1)), Some(1));
        // Ties are drawn by weight.
        let picks: Vec<usize> = (0..3_000)
            .filter_map(|_| u.due(6, &mut rng, |g| [1, 2, 0, 9][g]))
            .collect();
        let ones = picks.iter().filter(|&&g| g == 1).count();
        assert_eq!(picks.len(), 3_000);
        assert!((1_900..=2_100).contains(&ones), "{ones}");
        // Needs fall: the groups left need 2 and 1, nothing is urgent until the end.
        u.set(0, 0);
        u.set(1, 1);
        u.set(2, 2);
        assert_eq!(u.top, 2);
        assert_eq!(u.due(4, &mut rng, |_| 1), None);
        assert_eq!(u.due(2, &mut rng, |_| 1), Some(2));
        u.set(2, 1);
        assert_eq!(u.due(1, &mut rng, |_| 1), None, "single tracks go anywhere");
    }
}
